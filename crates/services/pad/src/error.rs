use std::io;
use std::path::PathBuf;

use atria_core::{FileWatchError, Recover, Recovery, UnavailableReason};

/// Errors of atria-pad.
///
/// A controller that can't be opened or read isn't one: it's skipped, or removed. Nor are
/// virtual devices that can't be made: that's [`Desktop::Failed`](crate::Desktop::Failed).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session is a test session that names no controllers, or whose display lies outside it:
    /// the service stays off rather than read the machine's controllers.
    #[error("the pad service has no backends in this session")]
    NotConfigured,
    /// The device directory, `/dev/input`, doesn't exist, or was removed.
    #[error("no device directory at {path}")]
    NoDirectory {
        /// The directory the service watches.
        path: PathBuf,
    },
    /// Watching the device directory failed.
    #[error("watching {path} for controllers")]
    Watch {
        /// The directory the service watches.
        path: PathBuf,
        /// Why watching failed.
        #[source]
        source: FileWatchError,
    },
    /// Listing the device directory failed.
    #[error("listing {path} for controllers")]
    List {
        /// The directory the service watches.
        path: PathBuf,
        /// Why listing failed.
        #[source]
        source: io::Error,
    },
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NoDirectory { .. } | Self::NotConfigured => Recovery::Unavailable,
            Self::Watch { .. } | Self::List { .. } => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        match self {
            Self::NotConfigured => Some(UnavailableReason::NotConfigured),
            _ => None,
        }
    }
}
