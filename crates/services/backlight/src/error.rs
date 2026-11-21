use std::io;
use std::path::PathBuf;

use atria_core::{Recover, Recovery};

/// Errors of atria-backlight.
///
/// A failed write isn't one: it's logged, and the service keeps running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The sysfs directory exists but can't be listed.
    #[error("listing backlight devices in {path}")]
    List {
        /// The sysfs directory the service was created with.
        path: PathBuf,
        /// Why listing failed.
        #[source]
        source: io::Error,
    },
    /// The socket that receives uevents can't be opened.
    #[error("opening the uevent monitor")]
    OpenMonitor(#[source] io::Error),
    /// Receiving uevents failed.
    #[error("receiving uevents")]
    Receive(#[source] io::Error),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        Recovery::Retry
    }
}
