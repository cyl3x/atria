use atria_core::{Recover, Recovery};

/// A boxed error from a library, which keeps its type out of the public interface.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-inhibit.
///
/// logind being absent or failing isn't one: the service keeps serving
/// `org.freedesktop.ScreenSaver` without it, and a compositor that can't be reached at the start
/// leaves `Idle` unavailable.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session bus can't be reached at the address, or refused the connection.
    #[error("connecting to the session bus at {address}")]
    Connect {
        /// The bus address the service was created with.
        address: String,
        /// Why it failed.
        #[source]
        source: Source,
    },
    /// Requesting `org.freedesktop.ScreenSaver` failed.
    #[error("requesting org.freedesktop.ScreenSaver")]
    RequestName(#[source] Source),
    /// Following the bus names of the clients that inhibit failed.
    #[error("following the bus names of inhibiting clients")]
    Names(#[source] atria_dbus::Error),
    /// The bus didn't tell its id.
    #[error("asking the session bus for its id")]
    BusId(#[source] Source),
    /// The bus closed the connection.
    #[error("the session bus closed the connection")]
    Disconnected,
    /// The connection to the compositor broke, or the compositor broke the protocol.
    #[error("the connection to the compositor")]
    Compositor(#[source] Source),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        Recovery::Retry
    }
}
