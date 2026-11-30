//! What a failure means: the [`Recovery`] every service error classifies itself by, the
//! [`UnavailableReason`] words a config shows while a service is unavailable, the
//! [`Availability`] the runtime publishes per service, and [`error_chain`] for logging an error
//! once with its sources. Also core's own [`Error`].

use std::convert::Infallible;
use std::io;

use serde::{Deserialize, Serialize};

/// Whether a service currently provides its state and takes actions.
///
/// The runtime publishes one per service. The UI shows a service that isn't `Available` as such,
/// not its last state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    /// Connecting to the backend, at the first start and at every restart.
    Starting,
    /// Connected; the state snapshot is current.
    Available,
    /// Failed or missing its backend.
    Unavailable {
        /// Why, short enough to show in a bar.
        reason: UnavailableReason,
        /// The error with its source chain, for logs and diagnostics, not for a bar.
        detail: String,
    },
}

impl Availability {
    /// The reason a config sees while this isn't [`Available`](Self::Available): `None` while it
    /// is, [`UnavailableReason::Starting`] while the service connects.
    #[must_use]
    pub fn reason(&self) -> Option<UnavailableReason> {
        match self {
            Self::Available => None,
            Self::Starting => Some(UnavailableReason::Starting),
            Self::Unavailable { reason, .. } => Some(*reason),
        }
    }
}

/// Why a service is [`Unavailable`](Availability::Unavailable), in words stable enough for a
/// config to show or match.
///
/// [`variant`](Self::variant) is the value of the library's `ServiceAvailability` a global's
/// `availability` holds.
///
/// An attempt's failure says it in the words of one call: `Shared::Unavailable` for a call that
/// meets a service that isn't available, whatever the reason, and `Shared::NotAllowed` for a call
/// the backend refused, which `NoPermission` is for the service as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnavailableReason {
    /// The service is connecting to its backend, at the first start and at every restart, or the
    /// backend hasn't said yet whether it can do what the global needs.
    Starting,
    /// The run failed and is restarted after a backoff.
    Restarting,
    /// The backend isn't there; the service starts again when it appears.
    NotRunning,
    /// The backend refused access.
    NoPermission,
    /// Something else holds what the service needs alone, such as the session's one
    /// authentication agent; the service starts again when it is let go.
    InUse,
    /// The machine lacks something the service needs and that someone must set up, such as the
    /// lock's PAM service; the service starts again when it appears.
    NotConfigured,
    /// The backend works but lacks what the global needs, such as a compositor without the
    /// protocol.
    NotSupported,
}

impl UnavailableReason {
    /// Every reason, in the order `ServiceAvailability` lists them after `available`.
    pub const ALL: [Self; 7] = [
        Self::Starting,
        Self::Restarting,
        Self::NotRunning,
        Self::NoPermission,
        Self::InUse,
        Self::NotConfigured,
        Self::NotSupported,
    ];

    /// The value of the library's `ServiceAvailability` for this reason.
    #[must_use]
    pub const fn variant(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Restarting => "restarting",
            Self::NotRunning => "not-running",
            Self::NoPermission => "no-permission",
            Self::InUse => "in-use",
            Self::NotConfigured => "not-configured",
            Self::NotSupported => "not-supported",
        }
    }

    /// The words for a person, as `msg stats` shows them.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Restarting => "restarting",
            Self::NotRunning => "not running",
            Self::NoPermission => "no permission",
            Self::InUse => "in use",
            Self::NotConfigured => "not configured",
            Self::NotSupported => "not supported",
        }
    }
}

/// What the runtime does after a service's work failed with an error.
///
/// There is no fatal class: no service error may end the shell. Only the UI thread has fatal
/// errors (the Wayland connection is lost), and it doesn't run under the runtime's supervision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// A transient failure, such as a broken connection or an unexpected reply: restart the
    /// service after a capped exponential backoff.
    Retry,
    /// The backend isn't there, such as a D-Bus service that isn't running or a missing Bluetooth
    /// adapter.
    ///
    /// The service is marked unavailable and restarted once its wait for the backend resolves. A
    /// backend that is back but fails again within a minute is retried after a backoff first.
    Unavailable,
    /// A failure of one piece of a service's work, such as a sensor that didn't read.
    ///
    /// The work item that returned it backs off and runs again, and the rest goes on
    /// ([`Work`](crate::actor::Work)). Anywhere else it is [`Retry`](Self::Retry).
    Backoff,
}

/// The recovery classification every service error type implements, usually by matching on its
/// variants.
pub trait Recover {
    /// How the runtime recovers from this error.
    fn recovery(&self) -> Recovery;

    /// The reason to show while this error keeps the service unavailable, when the recovery
    /// class and a refused access don't say it. `None` leaves it to the runtime.
    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        None
    }
}

impl Recover for Infallible {
    fn recovery(&self) -> Recovery {
        match *self {}
    }
}

/// Errors of atria-core.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The services thread or its runtime couldn't be started.
    #[error("starting the services thread")]
    ServicesThread(#[source] io::Error),
    /// The services thread has ended, so nothing more starts on it.
    #[error("the services thread has ended")]
    ServicesGone,
}

/// An error followed by its sources, `outer: inner`, as the runtime logs them.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("outer")]
    struct Outer(#[source] Inner);

    #[derive(Debug, thiserror::Error)]
    #[error("inner")]
    struct Inner;

    #[test]
    fn the_chain_joins_an_error_and_its_sources() {
        assert_eq!(error_chain(&Outer(Inner)), "outer: inner");
        assert_eq!(error_chain(&Inner), "inner");
    }

    #[test]
    fn the_seven_reason_words_are_the_ones_a_config_matches() {
        let words: Vec<&str> = UnavailableReason::ALL
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        assert_eq!(
            words,
            [
                "starting",
                "restarting",
                "not running",
                "no permission",
                "in use",
                "not configured",
                "not supported"
            ]
        );
        assert_eq!(
            Availability::Starting.reason(),
            Some(UnavailableReason::Starting)
        );
        assert_eq!(Availability::Available.reason(), None);
    }
}
