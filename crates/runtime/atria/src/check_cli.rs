//! `atria check`: [`atria::Shell::check`] on a config, printed. The problems and the lints go to
//! stderr (the lints are not logged: a build that fails on logged warnings must not fail on them)
//! and, with `--stats`, the config's numbers to stdout. As `--format json`, one document on
//! stdout holds both.
//!
//! Exit codes, as `atria msg`'s: see [`EXIT_CODES`].

use std::{io::Write, path::PathBuf, process::ExitCode};

use atria::check::text;
use atria::{Checked, Measured, ShellBuilder};
use atria_core::Severity;

use crate::stats_text;

/// The exit codes, for `--help`.
pub(crate) const EXIT_CODES: &str = "\
Exit codes:
  0  no problems
  1  the config has problems, printed on stderr; with --deny-warnings, warnings too
  2  wrong command line, or no --config while neither XDG_CONFIG_HOME nor HOME is set";

/// How `atria check` prints what it finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Format {
    /// The source lines, as a compiler shows them.
    Human,
    /// One line each.
    Short,
    /// One document on stdout.
    Json,
}

/// Exit code: the config has problems.
const PROBLEMS: u8 = 1;
/// Exit code: no config directory to look at.
const USAGE: u8 = 2;

/// What [`atria::Shell::check`] finds in the config in `dir`, or the reason there is nothing to
/// check.
pub(crate) fn check(
    shell: ShellBuilder,
    dir: Option<PathBuf>,
    with_stats: bool,
) -> Result<Checked, String> {
    let shell = match dir {
        Some(dir) => shell.config_dir(dir),
        None => shell,
    };
    shell
        .build()
        .and_then(|shell| {
            if with_stats {
                shell.check_with_stats()
            } else {
                shell.check()
            }
        })
        .map_err(|error| format!("error: {error}"))
}

/// Checks the config in `dir` and prints its problems and lints in `format`, and with
/// `with_stats` its numbers. With `deny_warnings`, any warning fails the check as a problem does.
pub(crate) fn run(
    shell: ShellBuilder,
    dir: Option<PathBuf>,
    with_stats: bool,
    deny_warnings: bool,
    format: Format,
) -> ExitCode {
    let checked = match check(shell, dir, with_stats) {
        Ok(found) => found,
        Err(line) => return report(&[line], USAGE),
    };
    let denied = deny_warnings
        && checked
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Warning);
    let code = if checked.failed() || denied {
        PROBLEMS
    } else {
        0
    };
    if format == Format::Json {
        let mut stdout = std::io::stdout().lock();
        // a closed stdout has nobody left to tell
        let _closed = writeln!(stdout, "{}", text::json(&checked));
        return ExitCode::from(code);
    }
    let printed = if format == Format::Short {
        checked
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.short(&checked.dir))
            .collect()
    } else if checked.diagnostics.is_empty() {
        Vec::new()
    } else {
        let styled = crate::layout::styled(&std::io::stderr());
        vec![text::human(&checked.diagnostics, &checked.dir, styled)]
    };
    let reported = report(&printed, code);
    if let Some(Measured { config, windows }) = checked.measured {
        let mut stdout = std::io::stdout().lock();
        let styled = crate::layout::styled(&std::io::stdout());
        // a closed stdout has nobody left to tell
        let rendered = stats_text::render_check(&config, &windows, styled);
        let _closed = writeln!(stdout, "{rendered}");
    }
    reported
}

fn report(lines: &[String], code: u8) -> ExitCode {
    let mut stderr = std::io::stderr().lock();
    for line in lines {
        // a closed stderr has nobody left to tell
        let _closed = writeln!(stderr, "{line}");
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/configs")
            .join(name)
    }

    #[test]
    fn lints_fail_the_check_only_under_deny_warnings() {
        let check = |deny| {
            run(
                atria::Shell::builder(),
                Some(fixture("lint-size-animated")),
                false,
                deny,
                Format::Human,
            )
        };
        assert_eq!(check(false), ExitCode::SUCCESS);
        assert_eq!(check(true), ExitCode::from(PROBLEMS));
    }

    #[test]
    fn a_slint_warning_fails_the_check_only_under_deny_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let shell = "import { LayerWindow } from \"@atria/lib.slint\";\n\
                     export component Panel inherits LayerWindow {\n\
                     Rectangle { padding-left: 4px; }\n\
                     }\n";
        std::fs::write(dir.path().join("shell.slint"), shell).unwrap();
        let check = |deny, format| {
            run(
                atria::Shell::builder(),
                Some(dir.path().into()),
                false,
                deny,
                format,
            )
        };
        for format in [Format::Human, Format::Short, Format::Json] {
            assert_eq!(check(false, format), ExitCode::SUCCESS);
            assert_eq!(check(true, format), ExitCode::from(PROBLEMS));
        }
    }

    #[test]
    fn a_config_that_doesnt_compile_fails_the_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("shell.slint"), "export component X {").unwrap();
        let code = run(
            atria::Shell::builder(),
            Some(dir.path().into()),
            true,
            false,
            Format::Human,
        );
        assert_eq!(code, ExitCode::from(PROBLEMS));
    }

    /// A config whose window imports a file that exports `Unused`, which no window uses.
    fn with_unused(unused: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let shell = "import { LayerWindow } from \"@atria/lib.slint\";\n\
                     import { Unused } from \"widgets.slint\";\n\
                     export component Panel inherits LayerWindow { Text { text: \"x\"; } }\n";
        std::fs::write(dir.path().join("shell.slint"), shell).unwrap();
        std::fs::write(dir.path().join("widgets.slint"), unused).unwrap();
        dir
    }

    #[test]
    fn a_component_no_window_uses_is_checked_whole() {
        let check = |dir: &tempfile::TempDir| {
            run(
                atria::Shell::builder(),
                Some(dir.path().into()),
                false,
                false,
                Format::Human,
            )
        };
        let broken = with_unused(
            "export component Unused { VerticalLayout { Rectangle { animate height { duration: 1s; } } } }",
        );
        assert_eq!(check(&broken), ExitCode::from(PROBLEMS));
        let fine = with_unused("export component Unused { VerticalLayout { Rectangle { } } }");
        assert_eq!(check(&fine), ExitCode::SUCCESS);
    }

    #[test]
    fn an_invalid_lock_table_fails_the_check() {
        let dir = with_unused("export component Unused { Rectangle { } }");
        let settings = dir.path().join("settings.toml");
        let check = || {
            run(
                atria::Shell::builder(),
                Some(dir.path().into()),
                false,
                false,
                Format::Human,
            )
        };
        std::fs::write(&settings, "[atria.lock]\nmethods = 5\n").unwrap();
        assert_eq!(check(), ExitCode::from(PROBLEMS));
        std::fs::write(&settings, "[atria.lock.methods.password]\n").unwrap();
        assert_eq!(check(), ExitCode::SUCCESS);
    }
}
