use atria_core::{Recover, Recovery};

/// Why the media service's run ends.
///
/// The service retries every error. A player that doesn't answer, answers with an error, or sends
/// properties of the wrong type isn't one: that's logged, and the player keeps what was read last
/// or takes defaults.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The bus can't be reached, a subscription or a read failed, or the connection closed.
    #[error("following the players on the session bus")]
    Bus(#[source] atria_dbus::Error),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Bus(_) => Recovery::Retry,
        }
    }
}
