use std::io;
use std::path::PathBuf;

use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-sway.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session isn't sway's: no socket is configured (`SWAYSOCK` isn't set).
    #[error("SWAYSOCK isn't set: this session isn't sway's")]
    NotConfigured,
    /// Connecting to sway's socket failed: it's missing (`NotFound`), refuses connections
    /// (`ConnectionRefused`: left behind, or not listening yet), or its backlog is full
    /// (`WouldBlock`).
    #[error("connecting to sway at {path}")]
    Connect {
        /// The socket path the service was created with.
        path: PathBuf,
        /// Why the connection failed.
        #[source]
        source: io::Error,
    },
    /// Sending a message to sway failed.
    #[error("writing to sway")]
    Write(#[source] io::Error),
    /// Receiving a message from sway failed.
    #[error("reading from sway")]
    Read(#[source] io::Error),
    /// sway closed a connection.
    #[error("sway closed the connection")]
    Closed,
    /// A message from sway doesn't start with the `i3-ipc` magic.
    #[error("a message from sway lacks the i3-ipc magic")]
    Magic,
    /// sway answered a request with a reply of another type.
    #[error("sway answered a request of type {request} with type {reply}")]
    Reply {
        /// The request's message type.
        request: u32,
        /// The reply's message type.
        reply: u32,
    },
    /// A reply or event doesn't have the shape this crate reads.
    #[error("parsing sway's {message}")]
    Parse {
        /// Which message: `get_tree`, `window event`, …
        message: &'static str,
        /// What doesn't fit.
        #[source]
        source: serde_json::Error,
    },
    /// sway answered the subscription with `success: false`.
    #[error("sway refused the event subscription")]
    Subscribe,
    /// sway announced that it's exiting or restarting.
    #[error("sway is shutting down")]
    Shutdown,
    /// The directory of sway's socket can't be watched for the socket to return.
    #[error("watching for sway's socket at {path}")]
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
            Self::Shutdown | Self::NotConfigured => Recovery::Unavailable,
            // an existing socket has no event to wait for: busy, not listening yet, or stale
            Self::Connect { .. }
            | Self::Write(_)
            | Self::Read(_)
            | Self::Closed
            | Self::Magic
            | Self::Reply { .. }
            | Self::Parse { .. }
            | Self::Subscribe
            | Self::Watch { .. } => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        matches!(self, Self::NotConfigured).then_some(UnavailableReason::NotConfigured)
    }
}
