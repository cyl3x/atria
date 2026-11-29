//! The D-Bus side: `org.freedesktop.PolicyKit1.AuthenticationAgent` on zbus, which only polkitd
//! may call. Calls are read into plain data here and handed to the actor, which owns the requests
//! and answers them.
//!
//! # Notes
//!
//! - **D-Bus:** on the system bus (`$DBUS_SYSTEM_BUS_ADDRESS`), the service serves
//!   `org.freedesktop.PolicyKit1.AuthenticationAgent` at
//!   `/org/atria/PolicyKit1/AuthenticationAgent` (`BeginAuthentication(action_id, message,
//!   icon_name, details, cookie, identities)`, answered when the request ends;
//!   `CancelAuthentication(cookie)`) and calls `RegisterAuthenticationAgent(("unix-session",
//!   {"session-id": …}), locale, path)` on `org.freedesktop.PolicyKit1.Authority`;
//!   `UnregisterAuthenticationAgent` once no window places the agent. The session id is logind's
//!   for this process (`GetSessionByPID`, or `GetSession("auto")` for a shell run as a systemd
//!   user service, which is in no session; then `Id`), or `Backends::session`. Only the owner of
//!   `org.freedesktop.PolicyKit1` may call the agent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use atria_core::{MAX_NAME_CHARS, bounded, bounded_line};
use tokio::sync::{mpsc, oneshot};
use zbus::message::Header;

use crate::helper::Cookie;
use crate::identity::{self, Raw};
use crate::machine::{Entry, Outcome};
use crate::state::Detail;

/// Where the agent's object is. polkitd calls it by the bus name of the registering connection.
pub(crate) const PATH: &str = "/org/atria/PolicyKit1/AuthenticationAgent";
/// The longest text kept of what polkitd sends, in characters: it is the user's to read in a
/// dialog, not ours to hold without a limit, and it comes without control or bidi characters.
const MAX_TEXT: usize = 1024;
/// The most details kept.
const MAX_DETAILS: usize = 16;

/// Calls from polkitd waiting for the actor: a few at a time.
pub(crate) const QUEUE: usize = 16;

/// A call for the actor to answer.
#[derive(Debug)]
pub(crate) enum Call {
    Begin {
        entry: Box<Entry>,
        outcome: oneshot::Sender<Outcome>,
    },
    Cancel(Cookie),
}

/// What polkitd's errors are named: polkit's own error domain.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub(crate) enum PolkitError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    Cancelled(String),
}

/// The interface object; it lives in the connection's object server.
#[derive(Debug)]
pub(crate) struct Server {
    calls: mpsc::Sender<Call>,
    /// The bus name of polkitd's connection: the only caller let in. While unknown, no one is.
    polkitd: Arc<Mutex<Option<String>>>,
}

impl Server {
    /// The object, and the calls it takes. `polkitd` is the bus name calls are taken from.
    pub(crate) fn new(polkitd: Arc<Mutex<Option<String>>>) -> (Self, mpsc::Receiver<Call>) {
        let (calls, received) = mpsc::channel(QUEUE);
        (Self { calls, polkitd }, received)
    }

    /// Refuses anyone but polkitd: whoever could call `BeginAuthentication` could put up a dialog
    /// that reads like polkit's, and `CancelAuthentication` could dismiss the real one.
    fn only_polkitd(&self, header: &Header<'_>) -> Result<(), PolkitError> {
        let polkitd = self.polkitd.lock().unwrap_or_else(PoisonError::into_inner);
        let caller = header.sender().map(zbus::names::UniqueName::as_str);
        if caller.is_some() && caller == polkitd.as_deref() {
            return Ok(());
        }
        tracing::warn!(
            caller,
            "a call to the agent from someone but polkitd: refused"
        );
        Err(PolkitError::Failed(
            "only polkitd may call the agent".into(),
        ))
    }
}

/// An identity polkit sent: `unix-user` with a `uid`, `unix-group` with a `gid`. Others (netgroups)
/// can't be authenticated through the helper.
fn raw(kind: &str, properties: &HashMap<String, zbus::OwnedVariant>) -> Option<Raw> {
    let number = |key: &str| {
        properties
            .get(key)
            .and_then(|value| u32::try_from(value).ok())
    };
    match kind {
        "unix-user" => number("uid").map(Raw::User),
        "unix-group" => number("gid").map(Raw::Group),
        _ => None,
    }
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Server {
    /// Answers once the user authenticated, cancelled, or the request failed: after minutes, if
    /// the user takes that long.
    #[expect(
        clippy::too_many_arguments,
        reason = "BeginAuthentication's signature in polkit's interface"
    )]
    async fn begin_authentication(
        &self,
        #[zbus(header)] header: Header<'_>,
        action_id: String,
        message: String,
        icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, zbus::OwnedVariant>)>,
    ) -> Result<(), PolkitError> {
        self.only_polkitd(&header)?;
        let raw: Vec<Raw> = identities
            .iter()
            .filter_map(|(kind, properties)| raw(kind, properties))
            .collect();
        let mut details: Vec<Detail> = details
            .into_iter()
            .map(|(key, value)| Detail {
                key: bounded_line(key, MAX_NAME_CHARS),
                value: bounded(value, MAX_TEXT),
            })
            .collect();
        details.sort_by(|a, b| a.key.cmp(&b.key));
        details.truncate(MAX_DETAILS);
        let entry = Entry {
            id: 0,
            cookie: Cookie(cookie),
            action_id: bounded_line(action_id, MAX_NAME_CHARS),
            message: bounded(message, MAX_TEXT),
            icon: bounded_line(icon_name, MAX_NAME_CHARS),
            details,
            // per request: accounts change, and a request is rare
            identities: identity::expand(raw).await,
        };
        let (outcome, answer) = oneshot::channel();
        self.calls
            .send(Call::Begin {
                entry: Box::new(entry),
                outcome,
            })
            .await
            .map_err(|_closed| restarting())?;
        match answer.await.map_err(|_dropped| restarting())? {
            Outcome::Authenticated => Ok(()),
            Outcome::Cancelled => Err(PolkitError::Cancelled(
                "the authentication was cancelled".into(),
            )),
            Outcome::Failed(reason) => Err(PolkitError::Failed(reason)),
        }
    }

    async fn cancel_authentication(
        &self,
        #[zbus(header)] header: Header<'_>,
        cookie: String,
    ) -> Result<(), PolkitError> {
        self.only_polkitd(&header)?;
        self.calls
            .send(Call::Cancel(Cookie(cookie)))
            .await
            .map_err(|_closed| restarting())
    }
}

/// The actor that answers calls has ended; the runtime starts a new one with a new connection.
fn restarting() -> PolkitError {
    PolkitError::Failed("the authentication agent is restarting".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unix_user_and_a_unix_group_are_identities_and_others_are_not() {
        let number = |value: u32| zbus::OwnedVariant::try_from(zbus::Variant::from(value)).unwrap();
        let properties = HashMap::from([
            ("uid".to_owned(), number(1000)),
            ("gid".to_owned(), number(100)),
        ]);
        assert!(matches!(
            raw("unix-user", &properties),
            Some(Raw::User(1000))
        ));
        assert!(matches!(
            raw("unix-group", &properties),
            Some(Raw::Group(100))
        ));
        assert!(raw("unix-netgroup", &properties).is_none());
        assert!(raw("unix-group", &HashMap::new()).is_none());
    }
}
