//! polkitd's side: finding the session, telling the authority this connection is its agent, and
//! following polkitd's connection, whose calls are the only ones the agent takes.

use std::collections::HashMap;

use atria_dbus::{Bus, own_session};
use zbus::{Connection, Proxy, Variant};

use crate::Error;
use crate::server::PATH as AGENT_PATH;

/// polkitd's bus name.
pub(crate) const POLKIT: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY: &str = "org.freedesktop.PolicyKit1.Authority";
pub(crate) const LOGIND: &str = "org.freedesktop.login1";

/// The id of the logind session this process belongs to, the subject polkit knows agents by. A
/// shell started as a systemd user service belongs to none, so logind's `auto` stands in for it:
/// the user's graphical session, which polkit's own tools fall back to as well.
pub(crate) async fn session_id(connection: &Connection) -> Result<String, zbus::Error> {
    let path = own_session(&Bus::from_connection(connection.clone())).await?;
    Proxy::new(connection, LOGIND, path, "org.freedesktop.login1.Session")
        .await?
        .get_property("Id")
        .await
}

/// The bus name of polkitd's connection, starting polkitd where the bus can activate it.
pub(crate) async fn owner(connection: &Connection) -> Result<String, Error> {
    let register = |source: zbus::Error| Error::Register {
        source: Box::new(source),
    };
    let dbus = zbus::fdo::DBusProxy::new(connection)
        .await
        .map_err(register)?;
    let name = zbus::names::BusName::try_from(POLKIT).map_err(register)?;
    if let Ok(owner) = dbus.get_name_owner(name.clone()).await {
        return Ok(owner.to_string());
    }
    // not running yet: a bus that can activate it does so for this call; one that can't fails it
    if let Err(error) = dbus
        .start_service_by_name(
            zbus::names::WellKnownName::from_static_str_unchecked(POLKIT),
            0,
        )
        .await
    {
        tracing::debug!(
            error = &error as &dyn std::error::Error,
            "polkitd isn't started on request"
        );
    }
    dbus.get_name_owner(name)
        .await
        .map(|owner| owner.to_string())
        .map_err(|error| register(error.into()))
}

/// The `unix-session` subject polkit knows an agent's session by.
fn subject(session: &str) -> (&'static str, HashMap<&'static str, Variant<'_>>) {
    (
        "unix-session",
        HashMap::from([("session-id", Variant::from(session))]),
    )
}

/// Registers this connection's agent object for `session`.
///
/// # Errors
///
/// [`Error::AgentExists`] when polkitd has an agent for the session already, [`Error::Register`]
/// for any other failure.
pub(crate) async fn register(
    connection: &Connection,
    session: &str,
    locale: &str,
) -> Result<(), Error> {
    let registered = connection
        .call_method(
            Some(POLKIT),
            AUTHORITY_PATH,
            Some(AUTHORITY),
            "RegisterAuthenticationAgent",
            &(subject(session), locale, AGENT_PATH),
        )
        .await;
    // polkitd's error is its own `Error.Failed` with this text
    // (`polkitbackendinteractiveauthority.c`); zbus turns some error names into variants, so the
    // text is looked for in whichever it is
    registered.map(drop).map_err(|error| {
        if error.to_string().contains("already exists") {
            Error::AgentExists
        } else {
            Error::Register {
                source: Box::new(error),
            }
        }
    })
}

/// Takes the agent back from polkitd, once no window places it.
pub(crate) async fn unregister(connection: &Connection, session: &str) -> Result<(), Error> {
    connection
        .call_method(
            Some(POLKIT),
            AUTHORITY_PATH,
            Some(AUTHORITY),
            "UnregisterAuthenticationAgent",
            &(subject(session), AGENT_PATH),
        )
        .await
        .map(drop)
        .map_err(|source| Error::Register {
            source: Box::new(source),
        })
}
