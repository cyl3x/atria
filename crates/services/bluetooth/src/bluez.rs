//! Talking to BlueZ on the system bus: the method calls the service makes, and what their errors
//! mean. Reading its objects and following its signals is the mirror's.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use atria_core::actor::Failure;
use atria_core::error_chain;
use tokio::time::sleep;
use tracing::debug;
use zbus::names::OwnedUniqueName;
use zbus::{Connection, ObjectPath, OwnedObjectPath, Variant};

use crate::agent;
use crate::objects::Interface;
use crate::state::BluetoothFailureReason;

pub(crate) const BLUEZ: &str = "org.bluez";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const AGENT_MANAGER: &str = "org.bluez.AgentManager1";
/// Where BlueZ serves its agent manager.
const AGENT_MANAGER_PATH: &str = "/org/bluez";
/// How often a pairing or connection that didn't reach the device is tried in all.
const ATTEMPTS: u32 = 2;
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// Parts of BlueZ's error messages for a device that didn't answer (`src/error.h`).
const UNREACHABLE: &[&str] = &[
    "page-timeout",
    "connection-timeout",
    "abort-by-local",
    "aborted-by-local",
    "Page Timeout",
    "Host is down",
];

pub(crate) async fn register_agent(
    connection: &Connection,
    bluez: &OwnedUniqueName,
) -> zbus::Result<()> {
    let path = ObjectPath::from_static_str_unchecked(agent::PATH);
    connection
        .call_method(
            Some(bluez.as_str()),
            AGENT_MANAGER_PATH,
            Some(AGENT_MANAGER),
            "RegisterAgent",
            &(&path, agent::CAPABILITY),
        )
        .await?;
    Ok(())
}

/// Makes the agent BlueZ's default, which answers pairings that devices start.
pub(crate) async fn request_default_agent(
    connection: &Connection,
    bluez: &OwnedUniqueName,
) -> zbus::Result<()> {
    let path = ObjectPath::from_static_str_unchecked(agent::PATH);
    connection
        .call_method(
            Some(bluez.as_str()),
            AGENT_MANAGER_PATH,
            Some(AGENT_MANAGER),
            "RequestDefaultAgent",
            &(&path,),
        )
        .await?;
    Ok(())
}

/// Takes the agent back, so BlueZ stops asking it.
pub(crate) async fn unregister_agent(
    connection: &Connection,
    bluez: &OwnedUniqueName,
) -> zbus::Result<()> {
    let path = ObjectPath::from_static_str_unchecked(agent::PATH);
    connection
        .call_method(
            Some(bluez.as_str()),
            AGENT_MANAGER_PATH,
            Some(AGENT_MANAGER),
            "UnregisterAgent",
            &(&path,),
        )
        .await?;
    Ok(())
}

/// A BlueZ object a call goes to, with what it needs to make the call from its own task.
#[derive(Debug, Clone)]
pub(crate) struct Remote {
    pub(crate) connection: Connection,
    pub(crate) bluez: OwnedUniqueName,
    pub(crate) path: OwnedObjectPath,
}

impl Remote {
    pub(crate) async fn call<B>(
        &self,
        interface: Interface,
        method: &str,
        body: &B,
    ) -> zbus::Result<()>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        self.connection
            .call_method(
                Some(self.bluez.as_str()),
                self.path.as_str(),
                Some(interface.name()),
                method,
                body,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn set(
        &self,
        interface: Interface,
        property: &str,
        value: impl Into<Variant<'static>>,
    ) -> zbus::Result<()> {
        self.connection
            .call_method(
                Some(self.bluez.as_str()),
                self.path.as_str(),
                Some(PROPERTIES),
                "Set",
                &(interface.name(), property, value.into()),
            )
            .await?;
        Ok(())
    }

    /// Pairs, then trusts the device, so it may connect back on its own, and connects it: what
    /// someone choosing a new device expects. A device that didn't answer is tried again once.
    pub(crate) async fn pair(&self) -> Result<(), Failure<BluetoothFailureReason>> {
        retrying(|| self.call(Interface::Device, "Pair", &()))
            .await
            .or_else(|error| {
                if named(&error, "AlreadyExists") {
                    Ok(())
                } else {
                    Err(error)
                }
            })
            .map_err(|error| failure(&error))?;
        self.set(Interface::Device, "Trusted", true)
            .await
            .map_err(|error| failure(&error))?;
        self.connect().await
    }

    /// Connects; a device that didn't answer is tried again once.
    pub(crate) async fn connect(&self) -> Result<(), Failure<BluetoothFailureReason>> {
        retrying(|| self.call(Interface::Device, "Connect", &()))
            .await
            .or_else(|error| {
                if named(&error, "AlreadyConnected") || detail(&error).contains("already-connected")
                {
                    Ok(())
                } else {
                    Err(error)
                }
            })
            .map_err(|error| failure(&error))
    }

    /// Starts discovery for this service, without BlueZ's default of a signal for every
    /// advertisement a device repeats.
    pub(crate) async fn start_discovery(&self) -> Result<(), Failure<BluetoothFailureReason>> {
        let filter = HashMap::from([("DuplicateData", Variant::from(false))]);
        if let Err(error) = self
            .call(Interface::Adapter, "SetDiscoveryFilter", &(filter,))
            .await
        {
            debug!(%error, "BlueZ took no discovery filter");
        }
        match self.call(Interface::Adapter, "StartDiscovery", &()).await {
            // this connection's discovery runs already
            Err(error) if named(&error, "InProgress") => Ok(()),
            result => result.map_err(|error| failure(&error)),
        }
    }
}

/// Tries `call` again after a moment when the device didn't answer, [`ATTEMPTS`] times in all.
async fn retrying<F, C>(mut call: F) -> zbus::Result<()>
where
    F: FnMut() -> C,
    C: Future<Output = zbus::Result<()>>,
{
    let mut attempt = 1;
    loop {
        match call().await {
            Err(error)
                if attempt < ATTEMPTS && reason(&error) == BluetoothFailureReason::Unreachable =>
            {
                debug!(%error, attempt, "the device didn't answer, trying again");
                attempt += 1;
                sleep(RETRY_DELAY).await;
            }
            result => return result,
        }
    }
}

/// Whether `error` is BlueZ's `org.bluez.Error.<name>`.
fn named(error: &zbus::Error, name: &str) -> bool {
    match error {
        zbus::Error::MethodError(error_name, _, _) => {
            error_name.as_str().strip_prefix("org.bluez.Error.") == Some(name)
        }
        _ => false,
    }
}

fn detail(error: &zbus::Error) -> &str {
    match error {
        zbus::Error::MethodError(_, Some(detail), _) => detail,
        _ => "",
    }
}

fn reason(error: &zbus::Error) -> BluetoothFailureReason {
    let shared = atria_dbus::failure::<BluetoothFailureReason>(error).reason;
    let zbus::Error::MethodError(name, detail, _) = error else {
        return shared;
    };
    let detail = detail.as_deref().unwrap_or_default();
    match name
        .as_str()
        .strip_prefix("org.bluez.Error.")
        .unwrap_or_default()
    {
        "AuthenticationRejected" | "Rejected" => BluetoothFailureReason::Rejected,
        "AuthenticationCanceled" | "Canceled" => BluetoothFailureReason::Cancelled,
        "AuthenticationFailed" => BluetoothFailureReason::AuthenticationFailed,
        "AuthenticationTimeout" => BluetoothFailureReason::TimedOut,
        "ConnectionAttemptFailed" => BluetoothFailureReason::Unreachable,
        "NotReady" | "Blocked" | "NotPermitted" | "NotAuthorized" => {
            BluetoothFailureReason::NotAllowed
        }
        "DoesNotExist" | "NotAvailable" => BluetoothFailureReason::NotFound,
        "InvalidArguments" => BluetoothFailureReason::Invalid,
        _ if detail.contains("adapter-not-powered") => BluetoothFailureReason::NotAllowed,
        _ if UNREACHABLE.iter().any(|part| detail.contains(part)) => {
            BluetoothFailureReason::Unreachable
        }
        _ => shared,
    }
}

/// How a call failed, in the service's reasons and with BlueZ's own message as the detail.
pub(crate) fn failure(error: &zbus::Error) -> Failure<BluetoothFailureReason> {
    let detail = match error {
        zbus::Error::MethodError(name, Some(text), _) => format!("{name}: {text}"),
        other => error_chain(other),
    };
    Failure::new(reason(error), detail)
}

#[cfg(test)]
mod tests {
    use zbus::Str;
    use zbus::message::Message;
    use zbus::names::ErrorName;

    use super::*;

    const HEADPHONES: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";

    fn error_reply(name: &str, detail: &str) -> zbus::Error {
        let call = Message::method_call(HEADPHONES, "Connect")
            .build(&())
            .unwrap();
        let reply = Message::error(&call.header(), ErrorName::try_from(name).unwrap())
            .build(&(Str::from(detail),))
            .unwrap();
        zbus::Error::from(reply)
    }

    #[test]
    fn bluez_errors_have_reasons() {
        for (name, detail, expected) in [
            (
                "org.bluez.Error.AuthenticationRejected",
                "",
                BluetoothFailureReason::Rejected,
            ),
            (
                "org.bluez.Error.AuthenticationCanceled",
                "",
                BluetoothFailureReason::Cancelled,
            ),
            (
                "org.bluez.Error.AuthenticationFailed",
                "",
                BluetoothFailureReason::AuthenticationFailed,
            ),
            (
                "org.bluez.Error.ConnectionAttemptFailed",
                "Page Timeout",
                BluetoothFailureReason::Unreachable,
            ),
            (
                "org.bluez.Error.Failed",
                "br-connection-page-timeout",
                BluetoothFailureReason::Unreachable,
            ),
            (
                "org.bluez.Error.Failed",
                "le-connection-abort-by-local",
                BluetoothFailureReason::Unreachable,
            ),
            (
                "org.bluez.Error.Failed",
                "br-connection-profile-unavailable",
                BluetoothFailureReason::Failed,
            ),
            (
                "org.bluez.Error.NotReady",
                "Resource Not Ready",
                BluetoothFailureReason::NotAllowed,
            ),
            (
                "org.bluez.Error.Blocked",
                "",
                BluetoothFailureReason::NotAllowed,
            ),
            (
                "org.bluez.Error.InProgress",
                "",
                BluetoothFailureReason::Failed,
            ),
            (
                "org.bluez.Error.DoesNotExist",
                "",
                BluetoothFailureReason::NotFound,
            ),
            (
                "org.freedesktop.DBus.Error.NoReply",
                "",
                BluetoothFailureReason::TimedOut,
            ),
            (
                "org.freedesktop.DBus.Error.UnknownObject",
                "",
                BluetoothFailureReason::NotFound,
            ),
        ] {
            assert_eq!(
                reason(&error_reply(name, detail)),
                expected,
                "{name}: {detail}"
            );
        }
    }

    #[test]
    fn a_failure_keeps_bluezs_message() {
        let failure = failure(&error_reply(
            "org.bluez.Error.Failed",
            "br-connection-page-timeout",
        ));
        assert_eq!(
            failure.detail,
            "org.bluez.Error.Failed: br-connection-page-timeout"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreachable_device_is_tried_twice() {
        let mut calls = 0;
        let result = retrying(|| {
            calls += 1;
            async {
                Err(error_reply(
                    "org.bluez.Error.Failed",
                    "br-connection-page-timeout",
                ))
            }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, 2);

        calls = 0;
        let result = retrying(|| {
            calls += 1;
            async { Err(error_reply("org.bluez.Error.AuthenticationFailed", "")) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, 1);
    }
}
