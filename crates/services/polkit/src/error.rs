use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-polkit.
///
/// A password that's refused isn't one: polkit's helper asks again, and the request's state says
/// how often it was refused.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There is no way to authenticate: neither polkit's helper socket nor a setuid helper exists.
    /// The service stays unavailable until one does.
    #[error("no polkit agent helper: {reason}")]
    NoHelper {
        /// What is missing.
        reason: String,
    },
    /// The session this process belongs to couldn't be found, so polkit can't be told whose agent
    /// this is.
    #[error("finding the session to register the agent for")]
    Session {
        /// What failed.
        #[source]
        source: Box<zbus::Error>,
    },
    /// polkitd refused the registration: an agent is registered for the session already (polkit
    /// allows one), such as polkit-gnome or another shell's.
    #[error("another authentication agent is registered for this session")]
    AgentExists,
    /// polkitd failed the registration for another reason, or isn't there.
    #[error("registering the authentication agent with polkit")]
    Register {
        /// What failed.
        #[source]
        source: Box<zbus::Error>,
    },
    /// The system bus can't be reached, polkitd's name can't be followed, or the connection ended.
    #[error("talking to the system bus")]
    Bus(#[source] atria_dbus::Error),
    /// Watching the directories the helper could appear in failed.
    #[error("watching for polkit's helper to appear")]
    Watch(#[source] atria_core::FileWatchError),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NoHelper { .. } | Self::AgentExists => Recovery::Unavailable,
            Self::Session { source } | Self::Register { source } if atria_dbus::absent(source) => {
                Recovery::Unavailable
            }
            _ => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        matches!(self, Self::AgentExists).then_some(UnavailableReason::InUse)
    }
}
