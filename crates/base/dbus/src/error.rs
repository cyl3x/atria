use std::io;
use std::sync::Arc;

use atria_core::actor::Failure;
use atria_core::definition::{FailureReason, Shared};
use atria_core::{Recover, Recovery};

/// A boxed zbus error, which keeps zbus's types out of the public interface.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-dbus.
///
/// Every one is [`Recovery::Retry`]: the bus or the daemon behind a name may come back.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The bus can't be reached at the address, or refused the connection, or didn't answer in
    /// time.
    #[error("connecting to the bus at {address}")]
    Connect {
        /// The bus address that was given.
        address: String,
        /// Why it failed.
        #[source]
        source: Source,
    },
    /// Subscribing to name changes, or asking the bus who owns a name, failed.
    #[error("following bus names")]
    Subscribe(#[source] Source),
    /// The bus closed the connection.
    #[error("the bus closed the connection")]
    Disconnected,
    /// A read found the connection broken.
    #[error("reading properties from the bus")]
    Read(#[source] Source),
}

impl Error {
    pub(crate) fn subscribe(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Subscribe(Box::new(source))
    }
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        Recovery::Retry
    }
}

/// Whether a failed call means the connection is broken, rather than that the peer answered with
/// an error, left, or was slow ([`timed_out`]).
pub fn broken(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::InputOutput(_) | zbus::Error::Connection(..)
    ) && !timed_out(error)
}

/// Whether `error` says the peer didn't answer in time: zbus's own method timeout, which a
/// connection from [`Bus::connect`](crate::Bus::connect) sets, or [`answered`](crate::answered)
/// running out. The peer is slow or hung, and the connection works.
pub fn timed_out(error: &zbus::Error) -> bool {
    matches!(error, zbus::Error::InputOutput(source) if source.kind() == io::ErrorKind::TimedOut)
}

/// The error of a call that got no answer in time, the same one zbus's method timeout makes.
pub(crate) fn no_answer() -> zbus::Error {
    zbus::Error::InputOutput(Arc::new(io::Error::new(
        io::ErrorKind::TimedOut,
        "no answer in time",
    )))
}

/// Whether `error` says the name has no owner, or the service is unknown to the bus.
pub fn absent(error: &zbus::Error) -> bool {
    use zbus::fdo::Error as Fdo;
    matches!(
        error,
        zbus::Error::FDO(error) if matches!(**error, Fdo::ServiceUnknown(_) | Fdo::NameHasNoOwner(_))
    )
}

/// The failure of a call that `error` ended, with a shared reason: what a daemon refused is
/// [`Shared::NotAllowed`], what it doesn't know [`Shared::NotFound`], a slow peer
/// [`Shared::TimedOut`], a broken connection or a name nobody owns [`Shared::Unavailable`], bad
/// arguments [`Shared::Invalid`], and anything else [`Shared::Failed`]. The detail is the error's
/// own line. A service refines it with its daemon's own error names ([`error_name`]).
pub fn failure<R: FailureReason>(error: &zbus::Error) -> Failure<R> {
    let name = error_name(error).unwrap_or_default();
    let shared = if timed_out(error) {
        Shared::TimedOut
    } else if broken(error) || absent(error) {
        Shared::Unavailable
    } else {
        by_name(&name)
    };
    Failure::shared(shared, error.to_string())
}

/// The D-Bus name of the error a peer answered with, such as
/// `org.freedesktop.NetworkManager.UnknownConnection`; `None` for an error that isn't an answer.
pub fn error_name(error: &zbus::Error) -> Option<String> {
    use zbus::DBusError as _;
    match error {
        zbus::Error::FDO(error) => Some(error.name().to_string()),
        zbus::Error::MethodError(name, ..) => Some(name.to_string()),
        _ => None,
    }
}

/// The shared reason a D-Bus error name stands for.
fn by_name(name: &str) -> Shared {
    let last = name.rsplit('.').next().unwrap_or_default();
    match last {
        "AccessDenied" | "PermissionDenied" | "NotAuthorized" => Shared::NotAllowed,
        "UnknownObject" | "UnknownMethod" | "UnknownInterface" | "UnknownProperty" => {
            Shared::NotFound
        }
        "NoReply" | "Timeout" | "TimedOut" => Shared::TimedOut,
        "NameHasNoOwner" | "ServiceUnknown" | "Disconnected" => Shared::Unavailable,
        "InvalidArgs" | "InvalidSignature" => Shared::Invalid,
        _ => Shared::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(
        Debug,
        Clone,
        Copy,
        Default,
        PartialEq,
        atria_core::definition::Shape,
        atria_core::definition::FailureReason,
    )]
    #[shape(name = "ProbeFailureReason")]
    enum Reason {
        /// It failed.
        #[default]
        Failed,
        /// Gone.
        Unavailable,
        /// Missing.
        NotFound,
        /// Refused.
        NotAllowed,
        /// Slow.
        TimedOut,
        /// Bad.
        Invalid,
    }

    fn named(name: &str) -> zbus::Error {
        zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(name).unwrap(),
            None,
            zbus::message::Message::method_call("/", "Ping")
                .build(&())
                .unwrap(),
        )
    }

    #[test]
    fn a_zbus_error_maps_to_the_shared_reasons() {
        let reason = |error: &zbus::Error| failure::<Reason>(error).reason;
        assert_eq!(
            reason(&named("org.freedesktop.DBus.Error.AccessDenied")),
            Reason::NotAllowed
        );
        assert_eq!(
            reason(&named("org.freedesktop.PolicyKit1.Error.NotAuthorized")),
            Reason::NotAllowed
        );
        assert_eq!(
            reason(&named("org.freedesktop.DBus.Error.UnknownMethod")),
            Reason::NotFound
        );
        assert_eq!(
            reason(&named("org.freedesktop.DBus.Error.InvalidArgs")),
            Reason::Invalid
        );
        assert_eq!(reason(&named("org.example.Error.Odd")), Reason::Failed);
        assert_eq!(reason(&no_answer()), Reason::TimedOut);
        assert_eq!(
            reason(&zbus::Error::InputOutput(Arc::new(io::Error::from(
                io::ErrorKind::BrokenPipe
            )))),
            Reason::Unavailable
        );
        let gone = zbus::Error::FDO(Box::new(zbus::fdo::Error::NameHasNoOwner("x".into())));
        assert_eq!(reason(&gone), Reason::Unavailable);
        assert_eq!(
            reason(&zbus::Error::Failure("plain".into())),
            Reason::Failed
        );
    }

    fn io_error(kind: io::ErrorKind) -> zbus::Error {
        zbus::Error::InputOutput(Arc::new(io::Error::from(kind)))
    }

    #[test]
    fn a_slow_peer_is_not_a_broken_connection() {
        let slow = io_error(io::ErrorKind::TimedOut);
        assert!(timed_out(&slow) && !broken(&slow));
        assert!(timed_out(&no_answer()) && !broken(&no_answer()));
        let gone = io_error(io::ErrorKind::BrokenPipe);
        assert!(broken(&gone) && !timed_out(&gone));
    }

    #[test]
    fn a_name_nobody_owns_is_absent() {
        let unknown = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("x".into())));
        let no_owner = zbus::Error::FDO(Box::new(zbus::fdo::Error::NameHasNoOwner("x".into())));
        assert!(absent(&unknown) && absent(&no_owner));
        assert!(!absent(&zbus::Error::Failure("x".into())));
    }
}
