use atria_core::{Recover, Recovery};

/// Errors of atria-network.
///
/// An action NetworkManager refuses isn't one: it's logged, and the service keeps running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// NetworkManager isn't on the system bus.
    #[error("NetworkManager isn't running")]
    NotRunning,
    /// NetworkManager left the system bus, or another process took its name.
    #[error("NetworkManager left the system bus")]
    Left,
    /// NetworkManager's manager object didn't answer a read, so there is no state to publish.
    #[error("reading NetworkManager's manager object")]
    Unreadable,
    /// The bus can't be reached, a subscription or a read failed, or the connection closed.
    #[error("reading NetworkManager from the system bus")]
    Bus(#[source] atria_dbus::Error),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NotRunning | Self::Left => Recovery::Unavailable,
            Self::Unreadable | Self::Bus(_) => Recovery::Retry,
        }
    }
}
