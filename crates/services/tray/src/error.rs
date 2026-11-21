use atria_core::{Recover, Recovery};

/// Errors of atria-tray.
///
/// An item that can't be read or doesn't answer isn't one: it's logged, and the item is left
/// out or keeps what was read last.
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
    /// Following the bus, the items' properties or who owns a name failed, or the connection broke.
    #[error("following the items on the session bus")]
    Bus(#[source] atria_dbus::Error),
    /// Requesting a name (the watcher's or the host's) failed.
    #[error("requesting {name}")]
    RequestName {
        /// The name.
        name: String,
        /// zbus's error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The host's name, which has the process id in it, belongs to another connection.
    #[error("{name} belongs to another connection")]
    HostNameTaken {
        /// The name.
        name: String,
    },
    /// Another watcher owns the name and didn't take this host or list its items.
    #[error("registering with the StatusNotifierWatcher that owns the name")]
    JoinWatcher(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The bus closed the connection.
    #[error("the session bus closed the connection")]
    Disconnected,
    /// A signal couldn't be sent: the connection broke.
    #[error("emitting {signal}")]
    Emit {
        /// The signal's name, such as `StatusNotifierItemRegistered`.
        signal: &'static str,
        /// zbus's error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Connect { .. }
            | Self::Bus(_)
            | Self::RequestName { .. }
            | Self::HostNameTaken { .. }
            | Self::JoinWatcher(_)
            | Self::Disconnected
            | Self::Emit { .. } => Recovery::Retry,
        }
    }
}
