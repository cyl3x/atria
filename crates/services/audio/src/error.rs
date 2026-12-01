use std::io;
use std::path::PathBuf;

use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-audio.
///
/// [`Connect`](Self::Connect) and [`Disconnected`](Self::Disconnected) leave the service
/// unavailable until PipeWire's socket takes connections again, and
/// [`NotConfigured`](Self::NotConfigured) for good; any other error restarts the run with a
/// backoff.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There's no runtime directory to find PipeWire's socket in.
    #[error("there's no runtime directory to find PipeWire's socket in")]
    NotConfigured,
    /// PipeWire's socket is missing or refuses connections: PipeWire isn't running there.
    #[error("connecting to PipeWire at {path}")]
    Connect {
        /// The socket path the service was created with.
        path: PathBuf,
        /// Usually `NotFound` or `ConnectionRefused`.
        #[source]
        source: io::Error,
    },
    /// PipeWire closed the connection, usually because it exited.
    #[error("PipeWire closed the connection")]
    Disconnected,
    /// PipeWire reported an error on the service's connection, the core or the client object.
    #[error("PipeWire reported an error on object {object}: {message}")]
    Pipewire {
        /// The object's id: 0 for the core, 1 for the client.
        object: u32,
        /// PipeWire's description.
        message: String,
        /// The error code PipeWire sent.
        #[source]
        source: io::Error,
    },
    /// Creating PipeWire's loop, context, or proxies, or sending a sync, failed.
    #[error("PipeWire: {what}")]
    Setup {
        /// What failed, such as `creating the context`.
        what: &'static str,
        /// libpipewire's error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The PipeWire loop failed to wait for events.
    #[error("running the PipeWire loop")]
    Loop(#[source] io::Error),
    /// The thread PipeWire runs on couldn't be started.
    #[error("starting the PipeWire thread")]
    Thread(#[source] io::Error),
    /// The PipeWire thread ended without saying why: it panicked.
    #[error("the PipeWire thread ended unexpectedly")]
    ThreadEnded,
    /// The directory of PipeWire's socket can't be watched for the socket to return.
    #[error("watching for PipeWire's socket at {path}")]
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
            Self::Connect { .. } | Self::Disconnected | Self::NotConfigured => {
                Recovery::Unavailable
            }
            Self::Pipewire { .. }
            | Self::Setup { .. }
            | Self::Loop(_)
            | Self::Thread(_)
            | Self::ThreadEnded
            | Self::Watch { .. } => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        matches!(self, Self::NotConfigured).then_some(UnavailableReason::NotConfigured)
    }
}
