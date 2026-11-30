use atria_core::{Recover, Recovery, UnavailableReason};

/// A boxed error from a library, which keeps its type out of the public interface.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Why the service can't reach the compositor.
///
/// [`NotConfigured`](Self::NotConfigured) and [`Connect`](Self::Connect) make the service
/// unavailable; the others end the run, which restarts. A compositor without one of the protocols
/// is no error: that global's state says it isn't supported, and the rest keeps working.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There is no compositor socket to connect to: `$WAYLAND_DISPLAY` is unset, or relative and
    /// `$XDG_RUNTIME_DIR` is unset.
    #[error("no Wayland display to connect to")]
    NotConfigured,
    /// Connecting to the compositor's socket, or reading its globals, failed.
    #[error("connecting to the compositor")]
    Connect {
        /// Why it failed.
        #[source]
        source: Source,
    },
    /// Waiting for the compositor's socket to appear failed.
    #[error("watching for the compositor's socket")]
    Watch(#[source] atria_core::FileWatchError),
    /// The connection to the compositor failed or the compositor broke the protocol.
    #[error("talking to the compositor")]
    Connection {
        /// Why it failed.
        #[source]
        source: Source,
    },
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NotConfigured | Self::Connect { .. } => Recovery::Unavailable,
            Self::Connection { .. } | Self::Watch(_) => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        matches!(self, Self::NotConfigured).then_some(UnavailableReason::NotConfigured)
    }
}
