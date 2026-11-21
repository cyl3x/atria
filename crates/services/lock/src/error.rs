use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-lock.
///
/// An answer that's refused isn't one: it's the state's [`LockFailure`](crate::LockFailure).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Nothing can authenticate the user, so the session must not be locked: the service stays
    /// unavailable until it can.
    #[error("no way to authenticate the user: {reason}")]
    NotUsable {
        /// What is missing, such as the PAM service file.
        reason: String,
    },
    /// Watching the directories that could make the methods usable failed.
    #[error("watching for the authentication methods to become usable")]
    Watch(#[source] atria_core::FileWatchError),
    /// The UI thread didn't report the compositor's lock.
    #[error("the UI thread didn't report the state of the session lock")]
    Platform,
}

impl Recover for Error {
    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        matches!(self, Self::NotUsable { .. }).then_some(UnavailableReason::NotConfigured)
    }

    fn recovery(&self) -> Recovery {
        match self {
            Self::NotUsable { .. } => Recovery::Unavailable,
            Self::Watch(_) | Self::Platform => Recovery::Retry,
        }
    }
}
