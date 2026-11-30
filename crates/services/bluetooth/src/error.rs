use atria_core::{Recover, Recovery};

/// zbus's error, kept out of the public signatures.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-bluetooth.
///
/// An action that fails isn't one: its failure ends its attempt, or is logged where it has none,
/// and the service keeps running. Neither is rfkill that can't be read: the state then has no
/// block to show.
///
/// [`NoBluez`](Self::NoBluez), [`BluezGone`](Self::BluezGone) and [`NoAdapter`](Self::NoAdapter)
/// leave the service unavailable until BlueZ runs with an adapter; any other error restarts the
/// run with a backoff.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Nobody owns `org.bluez`: BlueZ isn't running.
    #[error("BlueZ isn't running")]
    NoBluez,
    /// BlueZ left the bus, or another BlueZ took its name.
    #[error("BlueZ left the bus")]
    BluezGone,
    /// BlueZ runs without an adapter, or the last one went away.
    #[error("no bluetooth adapter")]
    NoAdapter,
    /// The system bus can't be reached, a subscription or a read failed, or the connection closed.
    #[error("reading BlueZ from the system bus")]
    Bus(#[source] atria_dbus::Error),
    /// BlueZ refused the pairing agent.
    #[error("registering the pairing agent")]
    RegisterAgent(#[source] Source),
    /// A text that should be a Bluetooth address isn't one.
    #[error("not a bluetooth address: {0:?}")]
    InvalidAddress(String),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NoBluez | Self::BluezGone | Self::NoAdapter => Recovery::Unavailable,
            Self::Bus(_) | Self::RegisterAgent(_) | Self::InvalidAddress(_) => Recovery::Retry,
        }
    }
}
