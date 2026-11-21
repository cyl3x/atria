use atria_core::{Recover, Recovery, UnavailableReason};

/// A boxed error from a library, which keeps its type out of the public interface.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-protocols.
///
/// A compositor without one of the protocols isn't one: that part's state says it isn't
/// supported, and the rest keeps working.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There is no compositor socket to connect to: `$WAYLAND_DISPLAY` or the runtime directory
    /// is unset.
    #[error("no Wayland display to connect to")]
    NotConfigured,
    /// The compositor's socket can't be connected to.
    #[error("connecting to the compositor")]
    Connect {
        /// Why it failed.
        #[source]
        source: Source,
    },
    /// The compositor's socket can't be watched for.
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
