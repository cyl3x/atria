//! The pinentry program gpg-agent runs: a binary of its own, so it runs apart from the shell's
//! process.

use std::process::ExitCode;

fn main() -> ExitCode {
    atria::logging::init();
    atria_pinentry::program::run(std::env::args_os().skip(1))
}
