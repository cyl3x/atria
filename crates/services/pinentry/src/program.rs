//! The `pinentry-atria` program: the pinentry gpg-agent runs (`pinentry-program`), which asks
//! the running shell instead of opening a window. It speaks the Assuan protocol on standard input
//! and output; without a shell that shows requests it runs the fallback pinentry, or refuses
//! every request as cancelled. Plain blocking I/O, without Wayland, Slint, or a runtime: the
//! process that holds the passphrase stays small.
//!
//! [`run`] is the whole program. It installs no log subscriber: the binary's `main` does, first.

use std::ffi::OsString;
use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use atria_core::{error_chain, protect_memory, runtime_dir};
use rustix::process::{getgid, getuid};
use tracing::{debug, error, warn};

use crate::client::{self, Asker, Nobody, Shell};

/// The environment variable that names the fallback pinentry where `--fallback` isn't given: the
/// package's wrapper sets it, since gpg-agent's `pinentry-program` takes no arguments.
pub const FALLBACK_VARIABLE: &str = "ATRIA_PINENTRY_FALLBACK";

/// The program's `--help` text, which the command line reference includes.
pub const USAGE: &str = "\
Usage: pinentry-atria [--fallback PROGRAM] [ARGUMENT...]

Asks the running atria shell for a passphrase, as gpg-agent's pinentry program: it speaks the
Assuan protocol on standard input and output. Without a shell that shows requests it runs the
fallback pinentry, or refuses every request as cancelled.

Options:
      --fallback PROGRAM  The pinentry to run when no shell shows requests
                          [default: $ATRIA_PINENTRY_FALLBACK, or none]
  -h, --help              Print this help
  -V, --version           Print the version

Every other argument, such as gpg-agent's `--display :0`, goes on to the fallback.

Exit codes:
  0  the conversation with gpg-agent ended
  1  gpg-agent's pipe failed, or the fallback pinentry couldn't be run, or an option was misused";

/// What the arguments ask for.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Help,
    Version,
    Serve {
        fallback: Option<PathBuf>,
        /// What gpg-agent passed besides `--fallback`, in order, for the fallback.
        kept: Vec<OsString>,
    },
}

/// Reads `arguments` (without the program's name). `Err` names the option that lacks its value.
fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Invocation, &'static str> {
    let mut fallback = None;
    let mut kept = Vec::new();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == "-h" || argument == "--help" {
            return Ok(Invocation::Help);
        }
        if argument == "-V" || argument == "--version" {
            return Ok(Invocation::Version);
        }
        if argument == "--fallback" {
            fallback = Some(arguments.next().ok_or("--fallback needs a program")?.into());
        } else if let Some(program) = argument
            .to_str()
            .and_then(|a| a.strip_prefix("--fallback="))
        {
            fallback = Some(PathBuf::from(program));
        } else {
            kept.push(argument);
        }
    }
    Ok(Invocation::Serve { fallback, kept })
}

/// Runs the program with the command line after its name, and returns its exit code: 0 when the
/// conversation with gpg-agent ended, 1 when gpg-agent's pipe failed, the fallback couldn't be
/// run, or an option was misused. Becomes the fallback (never returns) when it takes over.
///
/// Where no shell shows requests, `--fallback` (or [`FALLBACK_VARIABLE`]) names the program to
/// run, with every argument but `--fallback` itself; without one, every request is refused.
#[must_use]
pub fn run(arguments: impl IntoIterator<Item = OsString>) -> ExitCode {
    protect_memory();
    match parse(arguments) {
        Ok(Invocation::Help) => {
            print_line(USAGE);
            ExitCode::SUCCESS
        }
        Ok(Invocation::Version) => {
            print_line(concat!("pinentry-atria ", env!("CARGO_PKG_VERSION")));
            ExitCode::SUCCESS
        }
        Ok(Invocation::Serve { fallback, kept }) => serve(fallback, &kept),
        Err(message) => {
            error!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn print_line(text: &str) {
    if let Err(error) = writeln!(std::io::stdout(), "{text}") {
        debug!(error = &error as &dyn std::error::Error, "stdout is closed");
    }
}

fn serve(fallback: Option<PathBuf>, arguments: &[OsString]) -> ExitCode {
    let fallback = fallback.or_else(|| {
        std::env::var_os(FALLBACK_VARIABLE)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    });
    let sockets = runtime_dir::display_dir_from_env()
        .map(|dir| client::sockets_in(&dir))
        .unwrap_or_default();
    let mut asker: Box<dyn Asker> = match Shell::find(&sockets) {
        Some(shell) => Box::new(shell),
        None => match fallback {
            Some(program) => return hand_over(&program, arguments),
            None => Box::new(Nobody("no shell shows requests".to_owned())),
        },
    };
    // not `/proc/self`'s owner: that is root once the process isn't dumpable
    let owner = (getuid().as_raw(), getgid().as_raw());
    // Standard input carries gpg-agent's commands, never a passphrase, so its buffer needs no
    // wiping. Standard output carries the passphrase: `Stdout` is a `LineWriter` whose buffer can't
    // be wiped, so the reply is written to a duplicate of its descriptor, unbuffered.
    let output = match std::io::stdout().as_fd().try_clone_to_owned() {
        Ok(descriptor) => File::from(descriptor),
        Err(error) => {
            error!(
                error = &error as &dyn std::error::Error,
                "duplicating standard output"
            );
            return ExitCode::FAILURE;
        }
    };
    let served = client::serve(
        std::io::stdin().lock(),
        output,
        asker.as_mut(),
        std::process::id(),
        owner,
    );
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(error = error_chain(&error), "pinentry stopped");
            ExitCode::FAILURE
        }
    }
}

/// Becomes `program`: nothing of the conversation was read yet, so it starts where gpg-agent is.
fn hand_over(program: &Path, arguments: &[OsString]) -> ExitCode {
    debug!(program = %program.display(), "no shell shows requests: running the fallback pinentry");
    let failure = Command::new(program).args(arguments).exec();
    warn!(
        program = %program.display(),
        error = &failure as &dyn std::error::Error,
        "the fallback pinentry couldn't be run"
    );
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(arguments: &[&str]) -> Result<Invocation, &'static str> {
        parse(arguments.iter().map(OsString::from))
    }

    fn serving(fallback: Option<&str>, kept: &[&str]) -> Invocation {
        Invocation::Serve {
            fallback: fallback.map(PathBuf::from),
            kept: kept.iter().map(OsString::from).collect(),
        }
    }

    #[test]
    fn no_arguments_serve_without_a_fallback() {
        assert_eq!(parsed(&[]), Ok(serving(None, &[])));
    }

    #[test]
    fn the_fallback_is_taken_in_both_spellings() {
        assert_eq!(
            parsed(&["--fallback", "/bin/pinentry-gtk"]),
            Ok(serving(Some("/bin/pinentry-gtk"), &[]))
        );
        assert_eq!(
            parsed(&["--fallback=/bin/pinentry-gtk"]),
            Ok(serving(Some("/bin/pinentry-gtk"), &[]))
        );
    }

    #[test]
    fn the_last_fallback_wins() {
        assert_eq!(
            parsed(&["--fallback=a", "--fallback", "b"]),
            Ok(serving(Some("b"), &[]))
        );
    }

    #[test]
    fn other_arguments_are_kept_in_order() {
        assert_eq!(
            parsed(&["--display", ":0", "--fallback", "p", "--ttyname=/dev/pts/1"]),
            Ok(serving(
                Some("p"),
                &["--display", ":0", "--ttyname=/dev/pts/1"]
            ))
        );
    }

    #[test]
    fn help_and_version_are_recognised() {
        assert_eq!(parsed(&["-h"]), Ok(Invocation::Help));
        assert_eq!(parsed(&["--display", ":0", "--help"]), Ok(Invocation::Help));
        assert_eq!(parsed(&["-V"]), Ok(Invocation::Version));
        assert_eq!(parsed(&["--version"]), Ok(Invocation::Version));
    }

    #[test]
    fn a_fallback_needs_its_program() {
        assert!(parsed(&["--fallback"]).is_err());
    }

    #[test]
    fn the_usage_names_the_variable_and_the_exit_codes() {
        assert!(USAGE.contains(FALLBACK_VARIABLE));
        assert!(USAGE.contains("Exit codes:"));
    }
}
