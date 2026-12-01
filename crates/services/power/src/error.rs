use atria_core::{Recover, Recovery};

/// Why the power service's run ends: [`NotRunning`](Self::NotRunning) and
/// [`Left`](Self::Left) make the service unavailable until a daemon is back, the other is retried.
///
/// A daemon that answers a read with an error, or refuses a profile, isn't one: that's logged,
/// and the service keeps running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Neither UPower nor a power profiles daemon is on the system bus, and UPower can't be
    /// started.
    #[error("neither UPower nor a power profiles daemon is running")]
    NotRunning,
    /// The last of UPower and the power profiles daemon left the system bus.
    #[error("UPower and the power profiles daemon left the system bus")]
    Left,
    /// The bus can't be reached, a subscription or a read failed, or the connection closed.
    #[error("reading the power daemons from the system bus")]
    Bus(#[source] atria_dbus::Error),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NotRunning | Self::Left => Recovery::Unavailable,
            Self::Bus(_) => Recovery::Retry,
        }
    }
}
