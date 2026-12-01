use std::io;
use std::path::PathBuf;
use std::time::Duration;

use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-niri.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session isn't niri's: `NIRI_SOCKET` names no live socket.
    #[error("no live niri socket: this session isn't niri's")]
    NotConfigured,
    /// Connecting to niri's socket failed: it's missing (`NotFound`), refuses connections
    /// (`ConnectionRefused`: left behind, or not listening yet), or its backlog is full
    /// (`WouldBlock`).
    #[error("connecting to niri at {path}")]
    Connect {
        /// The socket path the service was created with.
        path: PathBuf,
        /// Why the connection failed.
        #[source]
        source: io::Error,
    },
    /// Sending a request to niri failed.
    #[error("writing to niri")]
    Write(#[source] io::Error),
    /// Receiving a reply or an event from niri failed.
    #[error("reading from niri")]
    Read(#[source] io::Error),
    /// niri didn't answer a request, or didn't send its state, in time.
    #[error("niri didn't answer `{request}` within {after:?}")]
    Timeout {
        /// The request that was sent.
        request: String,
        /// How long it was waited for.
        after: Duration,
    },
    /// niri closed a connection.
    #[error("niri closed the connection")]
    Closed,
    /// A reply doesn't have the shape this crate reads.
    #[error("parsing niri's reply to `{request}`")]
    Parse {
        /// The request that was sent.
        request: &'static str,
        /// What doesn't fit.
        #[source]
        source: serde_json::Error,
    },
    /// niri answered a read with an error.
    #[error("niri refused `{request}`: {message}")]
    Refused {
        /// The request that was sent.
        request: &'static str,
        /// What niri said.
        message: String,
    },
    /// niri is older than the first version with window positions and sizes (25.08), or reports a
    /// version that can't be read.
    #[error("niri {version} is not supported, 25.08 or later is needed")]
    NotSupported {
        /// The version niri reports.
        version: String,
    },
    /// The directory of niri's socket can't be watched for the socket to return.
    #[error("watching for niri's socket at {path}")]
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
            | Self::Refused { .. }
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
