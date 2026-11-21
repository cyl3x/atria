use std::io;
use std::path::PathBuf;

use atria_core::{Recover, Recovery};

/// Errors of atria-notifications.
///
/// The settings file's errors don't end a run: they're logged, and the settings start at their
/// defaults or are written again at the next change.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The bus can't be reached at the address, or refused the connection.
    #[error("connecting to the session bus at {address}")]
    Connect {
        /// The bus address the service was created with.
        address: String,
        /// zbus's error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Requesting `org.freedesktop.Notifications`, or following who owns it, failed.
    #[error("requesting org.freedesktop.Notifications")]
    RequestName(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The bus closed the connection.
    #[error("the session bus closed the connection")]
    Disconnected,
    /// A signal couldn't be sent: the connection broke.
    #[error("emitting {signal}")]
    Emit {
        /// The signal's name, such as `NotificationClosed`.
        signal: &'static str,
        /// zbus's error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The settings file exists but can't be read.
    #[error("reading the notification settings at {path}")]
    ReadSettings {
        /// The settings file the service was created with.
        path: PathBuf,
        /// Why reading failed.
        #[source]
        source: io::Error,
    },
    /// The settings file isn't settings: written by something else, or cut short.
    #[error("parsing the notification settings at {path}")]
    ParseSettings {
        /// The settings file the service was created with.
        path: PathBuf,
        /// What doesn't fit, with its line and column.
        #[source]
        source: serde_json::Error,
    },
    /// The settings file can't be written.
    #[error("writing the notification settings to {path}")]
    WriteSettings {
        /// The settings file the service was created with.
        path: PathBuf,
        /// Why writing failed.
        #[source]
        source: io::Error,
    },
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Connect { .. }
            | Self::RequestName(_)
            | Self::Disconnected
            | Self::Emit { .. }
            | Self::ReadSettings { .. }
            | Self::ParseSettings { .. }
            | Self::WriteSettings { .. } => Recovery::Retry,
        }
    }
}
