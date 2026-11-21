//! The internal modes of the shell's binary, which services start it in.

use std::io::Write as _;
use std::process::ExitCode;

/// What a helper mode runs.
type Helper = fn() -> ExitCode;

/// The helper modes: the word after the binary's name, and what runs then.
const MODES: &[(&str, Helper)] = &[("calculate", calculate)];

/// The Calculator service's evaluator.
fn calculate() -> ExitCode {
    match atria_calculator::calculate() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // the service reads stderr's last line, and a closed one has nobody to tell
            let _closed = writeln!(std::io::stderr(), "error: calculate: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the helper mode this process was started in, or returns `None` when it is no helper.
///
/// A service may start the shell's own binary as `<binary> <mode>` to run a part of its work in
/// a process of its own; call this first thing in `main` of every shell built on the library,
/// before anything is set up, and return its code when it is `Some`. It reads the command line,
/// so a config directory named like a mode is taken as the helper: pass it as `./<mode>`.
#[must_use]
pub fn run_helper() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next()?;
    if args.next().is_some() {
        return None;
    }
    helper_for(&mode.to_string_lossy())
}

fn helper_for(mode: &str) -> Option<ExitCode> {
    MODES
        .iter()
        .find(|(name, _)| *name == mode)
        .map(|(_, run)| run())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_mode_is_a_helper() {
        assert!(helper_for("~/.config/atria").is_none());
        assert!(helper_for("").is_none());
        assert!(MODES.iter().any(|(name, _)| *name == "calculate"));
    }
}
