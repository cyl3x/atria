//! The pinentry program gpg-agent runs. A binary of its own, linking none of the shell's
//! libraries, since it holds a passphrase.

use std::process::ExitCode;

fn main() -> ExitCode {
    atria::logging::init();
    atria_pinentry::program::run(std::env::args_os().skip(1))
}
