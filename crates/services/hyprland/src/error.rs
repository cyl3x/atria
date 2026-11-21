use std::io;
use std::path::PathBuf;
use std::time::Duration;

use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-hyprland.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session isn't Hyprland's: no live instance is named (`HYPRLAND_INSTANCE_SIGNATURE`).
    #[error("no live Hyprland instance: this session isn't Hyprland's")]
    NotConfigured,
    /// Connecting to one of Hyprland's sockets failed: it's missing (`NotFound`), refuses
    /// connections (`ConnectionRefused`: left behind, or not listening yet), or its backlog is
    /// full (`WouldBlock`).
    #[error("connecting to Hyprland at {path}")]
    Connect {
        /// The socket path the service was created with.
        path: PathBuf,
        /// Why the connection failed.
        #[source]
        source: io::Error,
    },
    /// Sending a request to Hyprland failed.
    #[error("writing to Hyprland")]
    Write(#[source] io::Error),
    /// Receiving a reply or an event from Hyprland failed.
    #[error("reading from Hyprland")]
    Read(#[source] io::Error),
    /// Hyprland didn't answer a request in time.
    #[error("Hyprland didn't answer `{request}` within {after:?}")]
    Timeout {
        /// The request that was sent.
        request: String,
        /// How long it was waited for.
        after: Duration,
    },
    /// Hyprland closed the event connection.
    #[error("Hyprland closed the event connection")]
    Closed,
    /// A reply doesn't have the shape this crate reads.
    #[error("parsing Hyprland's reply to `{request}`")]
    Parse {
        /// The request that was sent.
        request: &'static str,
        /// What doesn't fit.
        #[source]
        source: serde_json::Error,
    },
    /// Hyprland is older than the first version with a window identifier (`stableId`, 0.54), or
    /// reports a version that can't be read.
    #[error("Hyprland {version} is not supported, 0.54 or later is needed")]
    NotSupported {
        /// The version Hyprland reports.
        version: String,
    },
    /// The directory of Hyprland's socket can't be watched for the socket to return.
    #[error("watching for Hyprland's socket at {path}")]
    Watch {
        /// The socket path the service was created with.
        path: PathBuf,
        /// Why watching failed.
        #[source]
        source: atria_core::FileWatchError,
    },
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Connect { source, .. } if source.kind() == io::ErrorKind::NotFound => {
                Recovery::Unavailable
            }
            Self::NotSupported { .. } | Self::NotConfigured => Recovery::Unavailable,
            // an existing socket has no event to wait for: busy, not listening yet, or stale
            Self::Connect { .. }
            | Self::Write(_)
            | Self::Read(_)
            | Self::Timeout { .. }
            | Self::Closed
            | Self::Parse { .. }
            | Self::Watch { .. } => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        match self {
            Self::NotSupported { .. } => Some(UnavailableReason::NotSupported),
            Self::NotConfigured => Some(UnavailableReason::NotConfigured),
            _ => None,
        }
    }
}
