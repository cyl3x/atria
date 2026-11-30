use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-polkit, with the [`Recovery`] each leads to: [`Retry`](Recovery::Retry) unless
/// a variant says otherwise.
///
/// A password that's refused isn't one: polkit's helper asks again, and the request's state says
/// how often it was refused.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There is no way to authenticate: neither polkit's helper socket nor a setuid helper exists.
    /// The service is unavailable until one appears.
    #[error("no polkit agent helper: {reason}")]
    NoHelper {
        /// What is missing.
        reason: String,
    },
    /// The session this process belongs to couldn't be found, so polkit can't be told whose agent
    /// this is. Unavailable where logind isn't on the bus.
    #[error("finding the session to register the agent for")]
    Session {
        /// What failed.
        #[source]
        source: Box<zbus::Error>,
    },
    /// polkitd refused the registration: an agent is registered for the session already (polkit
    /// allows one), such as polkit-gnome or another shell's. Unavailable as `in use`; looked at
    /// again every 30 s.
    #[error("another authentication agent is registered for this session")]
    AgentExists,
    /// polkitd failed the registration for another reason, or isn't there (unavailable then).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bus_without_the_service_is_unavailable_and_other_bus_errors_are_retried() {
        let absent = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("x".into())));
        assert_eq!(
            Error::Session {
                source: Box::new(absent)
            }
            .recovery(),
            Recovery::Unavailable
        );
        let other = zbus::Error::Failure("x".into());
        assert_eq!(
            Error::Session {
                source: Box::new(other)
            }
            .recovery(),
            Recovery::Retry
        );
        assert_eq!(Error::AgentExists.recovery(), Recovery::Unavailable);
        assert_eq!(
            Error::AgentExists.unavailable_reason(),
            Some(UnavailableReason::InUse)
        );
    }
}
