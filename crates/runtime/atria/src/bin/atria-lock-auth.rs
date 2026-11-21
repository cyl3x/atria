//! One conversation of one authentication method of the lock screen, in a process of its own. A
//! binary of its own: it is the only one that links libpam, so a PAM module that crashes or hangs
//! fails a conversation instead of the shell.

use std::process::ExitCode;

fn main() -> ExitCode {
    atria::logging::init();
    atria_lock_pam::program::run(std::env::args_os().skip(1))
}
