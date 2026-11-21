//! The example shell: the atria runtime with a counter service of its own. An optional
//! argument names the config directory; without one it's `~/.config/atria`.

use std::process::ExitCode;

use atria::Shell;
use atria_core::error_chain;

fn main() -> ExitCode {
    // the Calculator service starts this binary as its helper
    if let Some(code) = atria::run_helper() {
        return code;
    }
    // the library installs no subscriber: the binary decides where the log lines go
    tracing_subscriber::fmt().init();
    let mut builder = custom_service::builder();
    if let Some(dir) = std::env::args_os().nth(1) {
        builder = builder.config_dir(dir);
    }
    match builder.build().and_then(Shell::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = error_chain(&error), "custom-service stopped");
            ExitCode::FAILURE
        }
    }
}
