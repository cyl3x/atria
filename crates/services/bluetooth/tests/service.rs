//! The bluetooth service on the actor runtime, against a fake BlueZ on a private `dbus-daemon`
//! used as the system bus, and fake rfkill devices: the state it publishes, what the windows
//! read and place, actions, pairing through its agent in every way a device pairs, and BlueZ or
//! its adapter going away and coming back. No test reaches the real BlueZ or the system bus.
//!
//! Real time: the bus is another process, and a paused clock would race it. The fake stays in
//! this file, as its scripts and its agent calls are this crate's own.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::assert_matches;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::future::{Future, poll_fn};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atria_bluetooth::{
    Accept, Address, Backends, Bluetooth, BluetoothConfig, BluetoothDiscovery,
    BluetoothFailureReason, BluetoothPairingAgent, BluetoothState, BluetoothView, Device, DeviceId,
    DeviceKind, EnterPasskey, EnterPinCode, Forget, Pair, Reject, RequestKind, Rfkill,
    RfkillSource, SetAlias, SetBlocked, SetConnected, SetDiscoverable, SetPowered, SetTrusted,
};
use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::AttemptValue;
use atria_test_support::{PrivateBus, until};
use futures_core::Stream;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::LocalSet;
use tokio::time::timeout;
use zbus::message::Type;
use zbus::{Connection, Message, MessageStream};
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long a call that shouldn't come is waited for.
const QUIET: Duration = Duration::from_millis(300);

const HCI0: &str = "/org/bluez/hci0";
const ADAPTER: &str = "00:1A:7D:DA:71:13";
const HEADPHONES: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_01";
const KEYBOARD: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_02";
const PHONE: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_03";
const BEACON: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_04";
const LATER: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_06";
const SPEAKER: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_05";
const ADAPTER1: &str = "org.bluez.Adapter1";
const DEVICE1: &str = "org.bluez.Device1";
const BATTERY1: &str = "org.bluez.Battery1";

fn address(text: &str) -> Address {
    text.parse().unwrap()
}

fn adapter() -> Address {
    address(ADAPTER)
}

/// The id of the device at `path`, whose address the path ends with.
fn id(path: &str) -> DeviceId {
    let last = path.rsplit('/').next().unwrap();
    let device = last.strip_prefix("dev_").unwrap().replace('_', ":");
    DeviceId {
        adapter: adapter(),
        device: address(&device),
    }
}

/// A property value as BlueZ sends it.
#[derive(Debug, Clone, PartialEq)]
enum Prop {
    Bool(bool),
    Text(String),
    Short(i16),
    Byte(u8),
    Path(&'static str),
}

impl Prop {
    fn value(&self) -> Variant<'static> {
        match self {
            Self::Bool(value) => Variant::from(*value),
            Self::Text(text) => Variant::from(text.clone()),
            Self::Short(value) => Variant::from(*value),
            Self::Byte(value) => Variant::from(*value),
            Self::Path(path) => Variant::from(ObjectPath::try_from(*path).unwrap()),
        }
    }
}

type Interfaces = BTreeMap<String, BTreeMap<String, Prop>>;
/// An object's interface with its properties: path, interface, properties.
type Object = (&'static str, &'static str, Vec<(&'static str, Prop)>);

fn values(properties: &BTreeMap<String, Prop>) -> HashMap<String, Variant<'static>> {
    properties
        .iter()
        .map(|(name, prop)| (name.clone(), prop.value()))
        .collect()
}

/// How the fake answers a method: an error, or a slow reply.
#[derive(Debug, Clone)]
enum Script {
    Fail(&'static str, &'static str),
    /// For `StartDiscovery` and `Set`: the property changes first, the reply comes this long after.
    SlowReply(Duration),
}

/// What the fake BlueZ shares with the tasks answering its calls.
#[derive(Debug)]
struct Shared {
    objects: Mutex<BTreeMap<String, Interfaces>>,
    calls: mpsc::UnboundedSender<String>,
    /// The agent registered last: its connection's name and its path.
    agent: Mutex<Option<(String, OwnedObjectPath)>>,
    /// How the next calls of a method on a path go, in order, before they go well.
    scripts: Mutex<HashMap<(String, String), VecDeque<Script>>>,
    /// How each device pairs; one that isn't here confirms a passkey.
    pairings: Mutex<HashMap<String, Pairing>>,
    /// The pairings that wait for the device's owner to type a passkey, by device path: whether
    /// it went through.
    typing: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Devices whose pairing was cancelled before it waited for the passkey.
    cancelled: Mutex<Vec<String>>,
}

/// How a device pairs, by what it can show and take, as BlueZ asks the agent.
#[derive(Debug, Clone, Copy)]
enum Pairing {
    /// Both show a passkey: the agent confirms it.
    Confirm,
    /// The agent shows a passkey to type on the device, as a keyboard's: it is shown, then typed.
    DisplayPasskey,
    /// The device shows a passkey, `123456`, to type into the agent.
    EnterPasskey,
    /// A PIN, `0000`.
    Pin,
}

/// The passkey a device that shows one displays.
const PASSKEY: u32 = 123_456;
/// The PIN a device from before Bluetooth 2.1 wants.
const PIN: &str = "0000";

/// BlueZ, as far as the service uses it: its objects as property maps behind its object manager,
/// the methods the service calls, and the signals BlueZ sends. Every call is recorded.
struct FakeBluez {
    connection: Connection,
    shared: Arc<Shared>,
    calls: mpsc::UnboundedReceiver<String>,
}

impl FakeBluez {
    async fn start(bus: &PrivateBus, objects: Vec<Object>) -> Self {
        let connection = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        let (sender, calls) = mpsc::unbounded_channel();
        let mut tree = BTreeMap::<String, Interfaces>::new();
        for (path, interface, properties) in objects {
            tree.entry(path.into())
                .or_default()
                .insert(interface.into(), props(properties));
        }
        let shared = Arc::new(Shared {
            objects: Mutex::new(tree),
            calls: sender,
            agent: Mutex::new(None),
            scripts: Mutex::new(HashMap::new()),
            pairings: Mutex::new(HashMap::new()),
            typing: Mutex::new(HashMap::new()),
            cancelled: Mutex::new(Vec::new()),
        });
        // before the name, so no call is lost
        let stream = MessageStream::from(&connection);
        tokio::spawn(serve(connection.clone(), Arc::clone(&shared), stream));
        connection.request_name("org.bluez").await.unwrap();
        Self {
            connection,
            shared,
            calls,
        }
    }

    /// Leaves the bus, as BlueZ does when it stops.
    async fn stop(self) {
        self.connection.close().await.unwrap();
    }

    /// Waits for a call, `Method /path` or `Set Name=value /path`, skipping others.
    async fn called(&mut self, wanted: &str) {
        timeout(PATIENCE, async {
            loop {
                let call = self.calls.recv().await.unwrap();
                if call == wanted {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no call {wanted}"));
    }

    async fn assert_not_called(&mut self, unwanted: &str) {
        let _quiet = timeout(QUIET, async {
            while let Some(call) = self.calls.recv().await {
                assert_ne!(call, unwanted);
            }
        })
        .await;
    }

    /// Fails if a call starting with `prefix` comes within `QUIET`.
    async fn assert_no_call_starting(&mut self, prefix: &str) {
        let _quiet = timeout(QUIET, async {
            while let Some(call) = self.calls.recv().await {
                assert!(!call.starts_with(prefix), "{call}");
            }
        })
        .await;
    }

    fn script(&self, method: &str, path: &str, scripts: Vec<Script>) {
        self.shared
            .scripts
            .lock()
            .unwrap()
            .insert((method.into(), path.into()), scripts.into());
    }

    fn pairing(&self, path: &str, pairing: Pairing) {
        self.shared
            .pairings
            .lock()
            .unwrap()
            .insert(path.into(), pairing);
    }

    /// Ends the pairing that waits for a passkey to be typed on the device at `path`.
    async fn typed(&self, path: &str, success: bool) {
        let waiting = timeout(PATIENCE, async {
            loop {
                let waiting = self.shared.typing.lock().unwrap().remove(path);
                if let Some(waiting) = waiting {
                    return waiting;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("no pairing waits for a passkey");
        waiting.send(success).unwrap();
    }

    /// BlueZ's `Cancel` to the registered agent.
    async fn cancel_agent(&self) {
        let (owner, agent) = self.shared.agent.lock().unwrap().clone().unwrap();
        self.connection
            .call_method(
                Some(owner.as_str()),
                agent.as_str(),
                Some("org.bluez.Agent1"),
                "Cancel",
                &(),
            )
            .await
            .unwrap();
    }

    /// A call of the registered agent's method about the device at `path`, as BlueZ makes it: its
    /// reply comes when the agent's does.
    fn ask_agent(
        &self,
        method: &'static str,
        path: &'static str,
        passkey: u32,
    ) -> tokio::task::JoinHandle<zbus::Result<Message>> {
        let device = ObjectPath::try_from(path).unwrap();
        self.ask_agent_with(method, (device, passkey))
    }

    /// As [`Self::ask_agent`], with the arguments the method takes.
    fn ask_agent_with<B>(
        &self,
        method: &'static str,
        body: B,
    ) -> tokio::task::JoinHandle<zbus::Result<Message>>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        let (owner, agent) = self.shared.agent.lock().unwrap().clone().unwrap();
        let connection = self.connection.clone();
        tokio::spawn(async move {
            connection
                .call_method(
                    Some(owner.as_str()),
                    agent.as_str(),
                    Some("org.bluez.Agent1"),
                    method,
                    &body,
                )
                .await
        })
    }

    async fn add(&self, path: &str, interface: &str, properties: Vec<(&str, Prop)>) {
        let properties = props(properties);
        self.shared
            .objects
            .lock()
            .unwrap()
            .entry(path.into())
            .or_default()
            .insert(interface.into(), properties.clone());
        let added = HashMap::from([(interface, values(&properties))]);
        self.connection
            .emit_signal(
                None::<&str>,
                "/",
                "org.freedesktop.DBus.ObjectManager",
                "InterfacesAdded",
                &(ObjectPath::try_from(path).unwrap(), added),
            )
            .await
            .unwrap();
    }

    async fn remove(&self, path: &str) {
        let removed = self.shared.objects.lock().unwrap().remove(path).unwrap();
        let interfaces: Vec<&str> = removed.keys().map(String::as_str).collect();
        emit_removed(&self.connection, path, interfaces).await;
    }

    async fn set(&self, path: &str, interface: &str, name: &str, prop: Prop) {
        set(&self.connection, &self.shared, path, interface, name, prop).await;
    }

    /// Removes a property and says so, as BlueZ does with `RSSI` once discovery ends.
    async fn invalidate(&self, path: &str, interface: &str, name: &str) {
        self.shared
            .objects
            .lock()
            .unwrap()
            .get_mut(path)
            .unwrap()
            .get_mut(interface)
            .unwrap()
            .remove(name);
        emit_changed(
            &self.connection,
            path,
            interface,
            &BTreeMap::new(),
            vec![name],
        )
        .await;
    }
}

fn props(properties: Vec<(&str, Prop)>) -> BTreeMap<String, Prop> {
    properties
        .into_iter()
        .map(|(name, prop)| (name.to_owned(), prop))
        .collect()
}

async fn set(
    connection: &Connection,
    shared: &Shared,
    path: &str,
    interface: &str,
    name: &str,
    prop: Prop,
) {
    shared
        .objects
        .lock()
        .unwrap()
        .get_mut(path)
        .unwrap()
        .get_mut(interface)
        .unwrap()
        .insert(name.into(), prop.clone());
    let changed = BTreeMap::from([(name.to_owned(), prop)]);
    emit_changed(connection, path, interface, &changed, Vec::new()).await;
}

async fn emit_changed(
    connection: &Connection,
    path: &str,
    interface: &str,
    changed: &BTreeMap<String, Prop>,
    invalidated: Vec<&str>,
) {
    connection
        .emit_signal(
            None::<&str>,
            path,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            &(interface, values(changed), invalidated),
        )
        .await
        .unwrap();
}

async fn emit_removed(connection: &Connection, path: &str, interfaces: Vec<&str>) {
    connection
        .emit_signal(
            None::<&str>,
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "InterfacesRemoved",
            &(ObjectPath::try_from(path).unwrap(), interfaces),
        )
        .await
        .unwrap();
}

async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

/// Answers each call on a task of its own, so `Pair` can wait for the agent meanwhile.
async fn serve(connection: Connection, shared: Arc<Shared>, mut stream: MessageStream) {
    while let Some(Ok(message)) = next(&mut stream).await {
        if message.message_type() == Type::MethodCall {
            tokio::spawn(answer(connection.clone(), Arc::clone(&shared), message));
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per BlueZ method the fake answers"
)]
async fn answer(connection: Connection, shared: Arc<Shared>, message: Message) {
    let header = message.header();
    let path = header.path().map(ToString::to_string).unwrap_or_default();
    let interface = header
        .interface()
        .map(ToString::to_string)
        .unwrap_or_default();
    let member = header.member().map(ToString::to_string).unwrap_or_default();
    let body = message.body();
    let replied = match (interface.as_str(), member.as_str()) {
        ("org.freedesktop.DBus.ObjectManager", "GetManagedObjects") => {
            connection.reply(&header, &shared.managed()).await
        }
        ("org.freedesktop.DBus.Properties", "GetAll") => {
            let (wanted,): (String,) = body.deserialize().unwrap();
            shared.record(format!("GetAll {wanted} {path}"));
            if let Some(properties) = shared.properties(&path, &wanted) {
                connection.reply(&header, &properties).await
            } else {
                let error = "org.freedesktop.DBus.Error.UnknownObject";
                connection
                    .reply_error(&header, error, &("no such object",))
                    .await
            }
        }
        ("org.freedesktop.DBus.Properties", "Set") => {
            let (target, name, value): (String, String, OwnedVariant) = body.deserialize().unwrap();
            let prop = value.downcast_ref::<bool>().map_or_else(
                |_| Prop::Text(value.downcast_ref::<&str>().unwrap().to_owned()),
                Prop::Bool,
            );
            shared.record(format!("Set {name}={prop:?} {path}"));
            let script = shared.scripted(&format!("Set {name}"), &path);
            if let Some(Script::Fail(error, detail)) = script {
                connection.reply_error(&header, error, &(detail,)).await
            } else {
                set(&connection, &shared, &path, &target, &name, prop).await;
                if let Some(Script::SlowReply(delay)) = script {
                    tokio::time::sleep(delay).await;
                }
                connection.reply(&header, &()).await
            }
        }
        ("org.bluez.AgentManager1", "RegisterAgent") => {
            let (agent, capability): (OwnedObjectPath, String) = body.deserialize().unwrap();
            shared.record(format!("RegisterAgent {capability}"));
            let owner = header.sender().unwrap().to_string();
            *shared.agent.lock().unwrap() = Some((owner, agent));
            connection.reply(&header, &()).await
        }
        (ADAPTER1, "StartDiscovery" | "StopDiscovery") => {
            shared.record(format!("{member} {path}"));
            let slow = shared.scripted(&member, &path);
            if let Some(Script::Fail(error, detail)) = slow {
                return connection
                    .reply_error(&header, error, &(detail,))
                    .await
                    .unwrap();
            }
            let discovering = Prop::Bool(member == "StartDiscovery");
            set(
                &connection,
                &shared,
                &path,
                ADAPTER1,
                "Discovering",
                discovering,
            )
            .await;
            if let Some(Script::SlowReply(delay)) = slow {
                tokio::time::sleep(delay).await;
            }
            connection.reply(&header, &()).await
        }
        (ADAPTER1, "RemoveDevice") => {
            let (device,): (OwnedObjectPath,) = body.deserialize().unwrap();
            shared.record(format!("RemoveDevice {}", device.as_str()));
            let removed = shared.objects.lock().unwrap().remove(device.as_str());
            if let Some(removed) = removed {
                let interfaces: Vec<&str> = removed.keys().map(String::as_str).collect();
                emit_removed(&connection, device.as_str(), interfaces).await;
            }
            connection.reply(&header, &()).await
        }
        (DEVICE1, "Connect" | "Disconnect") => {
            shared.record(format!("{member} {path}"));
            if let Some(Script::Fail(error, detail)) = shared.scripted(&member, &path) {
                connection.reply_error(&header, error, &(detail,)).await
            } else {
                let connected = Prop::Bool(member == "Connect");
                set(&connection, &shared, &path, DEVICE1, "Connected", connected).await;
                connection.reply(&header, &()).await
            }
        }
        ("org.bluez.AgentManager1", "UnregisterAgent") => {
            shared.record("UnregisterAgent".into());
            *shared.agent.lock().unwrap() = None;
            connection.reply(&header, &()).await
        }
        (DEVICE1, "CancelPairing") => {
            shared.record(format!("CancelPairing {path}"));
            let waiting = shared.typing.lock().unwrap().remove(&path);
            match waiting {
                Some(waiting) => waiting.send(false).unwrap_or_default(),
                None => shared.cancelled.lock().unwrap().push(path.clone()),
            }
            connection.reply(&header, &()).await
        }
        (DEVICE1, "Pair") => {
            shared.record(format!("Pair {path}"));
            pair(&connection, &shared, &header, &path).await
        }
        _ => {
            shared.record(format!("{member} {path}"));
            connection.reply(&header, &()).await
        }
    };
    replied.unwrap();
}

impl Shared {
    fn record(&self, call: String) {
        // a test that ended takes no more calls
        self.calls.send(call).unwrap_or_default();
    }

    fn scripted(&self, method: &str, path: &str) -> Option<Script> {
        self.scripts
            .lock()
            .unwrap()
            .get_mut(&(method.to_owned(), path.to_owned()))
            .and_then(VecDeque::pop_front)
    }

    fn managed(
        &self,
    ) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, Variant<'static>>>> {
        let objects = self.objects.lock().unwrap();
        objects
            .iter()
            .map(|(path, interfaces)| {
                let interfaces = interfaces
                    .iter()
                    .map(|(name, properties)| (name.clone(), values(properties)))
                    .collect();
                (
                    OwnedObjectPath::try_from(path.as_str()).unwrap(),
                    interfaces,
                )
            })
            .collect()
    }

    fn properties(&self, path: &str, interface: &str) -> Option<HashMap<String, Variant<'static>>> {
        let objects = self.objects.lock().unwrap();
        objects.get(path)?.get(interface).map(values)
    }
}

/// What the agent's refusal of a question becomes for the pairing, as BlueZ reports it.
fn refusal(error: &zbus::Error) -> (&'static str, &'static str) {
    match error {
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.Rejected" => (
            "org.bluez.Error.AuthenticationRejected",
            "Authentication Rejected",
        ),
        zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.Canceled" => {
            CANCELED
        }
        _ => (
            "org.bluez.Error.AuthenticationFailed",
            "Authentication Failed",
        ),
    }
}

const CANCELED: (&str, &str) = (
    "org.bluez.Error.AuthenticationCanceled",
    "Authentication Canceled",
);

/// A call of the agent's method, as BlueZ makes it.
async fn ask<B>(
    connection: &Connection,
    agent: &(String, OwnedObjectPath),
    method: &str,
    body: &B,
) -> zbus::Result<Message>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    connection
        .call_method(
            Some(agent.0.as_str()),
            agent.1.as_str(),
            Some("org.bluez.Agent1"),
            method,
            body,
        )
        .await
}

/// Pairs as BlueZ does with the device's kind of pairing: the agent is asked in its way, and the
/// device is paired and bonded, or pairing fails as the agent answered.
#[expect(clippy::too_many_lines, reason = "one arm per way a device pairs")]
async fn pair(
    connection: &Connection,
    shared: &Shared,
    header: &zbus::message::Header<'_>,
    path: &str,
) -> zbus::Result<()> {
    let agent = shared.agent.lock().unwrap().clone();
    let Some(agent) = agent else {
        return connection
            .reply_error(
                header,
                "org.bluez.Error.AuthenticationFailed",
                &("no agent",),
            )
            .await;
    };
    let pairing = shared
        .pairings
        .lock()
        .unwrap()
        .get(path)
        .copied()
        .unwrap_or(Pairing::Confirm);
    let device = ObjectPath::try_from(path).unwrap();
    let asked: Result<(), (&str, &str)> = async {
        match pairing {
            Pairing::Confirm => ask(
                connection,
                &agent,
                "RequestConfirmation",
                &(&device, PASSKEY),
            )
            .await
            .map(drop)
            .map_err(|error| refusal(&error)),
            Pairing::DisplayPasskey => {
                for entered in [0_u16, 3] {
                    ask(
                        connection,
                        &agent,
                        "DisplayPasskey",
                        &(&device, 42_u32, entered),
                    )
                    .await
                    .map_err(|error| refusal(&error))?;
                }
                if shared.cancelled.lock().unwrap().iter().any(|p| p == path) {
                    return Err(CANCELED);
                }
                let (typed, waiting) = oneshot::channel();
                shared.typing.lock().unwrap().insert(path.into(), typed);
                match waiting.await {
                    Ok(true) => Ok(()),
                    _ => Err(CANCELED),
                }
            }
            Pairing::EnterPasskey => {
                let reply = ask(connection, &agent, "RequestPasskey", &(&device,))
                    .await
                    .map_err(|error| refusal(&error))?;
                let typed: u32 = reply
                    .body()
                    .deserialize()
                    .map_err(|error| refusal(&error))?;
                if typed == PASSKEY {
                    Ok(())
                } else {
                    Err(refusal(&zbus::Error::Failure("wrong passkey".into())))
                }
            }
            Pairing::Pin => {
                let reply = ask(connection, &agent, "RequestPinCode", &(&device,))
                    .await
                    .map_err(|error| refusal(&error))?;
                let typed: String = reply
                    .body()
                    .deserialize()
                    .map_err(|error| refusal(&error))?;
                if typed == PIN {
                    Ok(())
                } else {
                    Err(refusal(&zbus::Error::Failure("wrong PIN".into())))
                }
            }
        }
    }
    .await;
    match asked {
        Ok(()) => {
            for property in ["Paired", "Bonded"] {
                set(
                    connection,
                    shared,
                    path,
                    DEVICE1,
                    property,
                    Prop::Bool(true),
                )
                .await;
            }
            connection.reply(header, &()).await
        }
        Err((name, text)) => {
            // BlueZ tells the agent its question is over
            let _ended = ask(connection, &agent, "Cancel", &()).await;
            connection.reply_error(header, name, &(text,)).await
        }
    }
}

fn hci0(powered: bool) -> Object {
    (
        HCI0,
        ADAPTER1,
        vec![
            ("Address", Prop::Text(ADAPTER.into())),
            ("Name", Prop::Text("laptop".into())),
            ("Alias", Prop::Text("laptop".into())),
            ("Powered", Prop::Bool(powered)),
            ("Discovering", Prop::Bool(false)),
            ("Discoverable", Prop::Bool(false)),
            ("Pairable", Prop::Bool(true)),
        ],
    )
}

/// A device's properties: `name` may be missing, as for a device that gave none.
fn device(
    path: &'static str,
    name: Option<&'static str>,
    icon: &'static str,
    paired: bool,
    connected: bool,
) -> Object {
    let address = id(path).device.to_string();
    let alias = name.map_or_else(|| address.replace(':', "-"), str::to_owned);
    let mut properties = vec![
        ("Address", Prop::Text(address)),
        ("Adapter", Prop::Path(HCI0)),
        ("Alias", Prop::Text(alias)),
        ("Icon", Prop::Text(icon.into())),
        ("Paired", Prop::Bool(paired)),
        ("Bonded", Prop::Bool(paired)),
        ("Trusted", Prop::Bool(paired)),
        ("Connected", Prop::Bool(connected)),
        ("Blocked", Prop::Bool(false)),
    ];
    if let Some(name) = name {
        properties.push(("Name", Prop::Text(name.into())));
    }
    (path, DEVICE1, properties)
}

/// An adapter with a connected pair of headphones reporting their battery, a paired keyboard, a
/// phone seen before, and a beacon without a name.
fn a_laptop() -> Vec<Object> {
    vec![
        hci0(true),
        device(
            HEADPHONES,
            Some("Headphones"),
            "audio-headphones",
            true,
            true,
        ),
        (HEADPHONES, BATTERY1, vec![("Percentage", Prop::Byte(80))]),
        device(KEYBOARD, Some("Keyboard"), "input-keyboard", true, false),
        device(PHONE, Some("Phone"), "phone", false, false),
        device(BEACON, None, "", false, false),
    ]
}

/// An rfkill device of the test's own: a socket the service connects to.
struct FakeRfkill {
    dir: TempDir,
    listener: UnixListener,
}

impl FakeRfkill {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let listener = UnixListener::bind(dir.path().join("rfkill")).unwrap();
        Self { dir, listener }
    }

    fn source(&self) -> RfkillSource {
        RfkillSource::Socket(self.dir.path().join("rfkill"))
    }

    async fn opened(&self) -> UnixStream {
        timeout(PATIENCE, self.listener.accept())
            .await
            .expect("the service never opened rfkill")
            .unwrap()
            .0
    }
}

/// An rfkill event for a Bluetooth radio, as the kernel sends it.
fn rfkill_event(index: u32, op: u8, soft: bool, hard: bool) -> [u8; 8] {
    let [a, b, c, d] = index.to_ne_bytes();
    [a, b, c, d, 2, op, u8::from(soft), u8::from(hard)]
}

const RFKILL_ADD: u8 = 0;
const RFKILL_CHANGE: u8 = 2;
const RFKILL_CHANGE_ALL: u8 = 3;

type Running = atria_test_support::Running<Bluetooth>;

fn start(bus: &PrivateBus, rfkill: RfkillSource) -> Running {
    Running::start(BluetoothConfig::new(Backends {
        system_bus: bus.address.clone(),
        rfkill,
    }))
}

/// Without rfkill: a path where nothing is.
fn no_rfkill(bus: &PrivateBus) -> Running {
    start(
        bus,
        RfkillSource::Device(PathBuf::from("/nonexistent/rfkill")),
    )
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// What the windows do: read the adapters and devices, read the block, place the discovery, and
/// place the agent.
#[derive(Debug, Clone, Copy, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "what each kind of window does, one flag each"
)]
struct Wanting {
    objects: bool,
    rfkill: bool,
    discovery: bool,
    agent: bool,
}

const OBJECTS: Wanting = Wanting {
    objects: true,
    rfkill: false,
    discovery: false,
    agent: false,
};
const DISCOVERING: Wanting = Wanting {
    discovery: true,
    ..OBJECTS
};
const PAIRING: Wanting = Wanting {
    agent: true,
    ..OBJECTS
};

fn wants(wanting: Wanting) -> DemandOf<Bluetooth> {
    let mut demand = Demand::default();
    if wanting.objects {
        demand = demand
            .read(BluetoothView::ADAPTERS)
            .read(BluetoothView::DEVICES)
            .read(BluetoothView::DISCOVERING);
    }
    if wanting.rfkill {
        demand = demand.read(BluetoothView::RFKILL);
    }
    if wanting.discovery {
        demand = demand.place(BluetoothDiscovery);
    }
    if wanting.agent {
        demand = demand.place(BluetoothPairingAgent);
    }
    demand
}

/// The state the service published last.
fn state(running: &Running) -> BluetoothState {
    (*running.snapshot.borrow().value).clone()
}

/// Waits until the device at `path` matches `check`, and returns it.
async fn device_until(
    running: &mut Running,
    path: &str,
    check: impl Fn(&Device) -> bool,
) -> Device {
    let id = id(path);
    let snapshot = until(&mut running.snapshot, |state| {
        find(state, id).is_some_and(&check)
    })
    .await;
    find(&snapshot, id).unwrap().clone()
}

fn find(state: &BluetoothState, id: DeviceId) -> Option<&Device> {
    state.devices.iter().find(|device| device.id == id)
}

fn pair_with(path: &str) -> Pair {
    Pair {
        device_id: id(path).to_string(),
    }
}

fn adapter_id() -> String {
    ADAPTER.into()
}

fn connect(path: &str, connected: bool) -> SetConnected {
    SetConnected {
        device_id: id(path).to_string(),
        connected,
    }
}

/// The question the agent shows, once it does.
async fn request_until(running: &mut Running) -> atria_bluetooth::AgentRequest {
    until(&mut running.snapshot, |state| state.request.is_some())
        .await
        .request
        .clone()
        .unwrap()
}

fn answer_id(request: &atria_bluetooth::AgentRequest) -> String {
    request.id.to_string()
}

#[tokio::test]
async fn the_adapter_and_its_devices_are_published_in_order() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));

        running.reach(&Availability::Available).await;
        let state = until(&mut running.snapshot, |state| state.devices.len() == 4)
            .await
            .clone();
        let state = BluetoothState::clone(&state);
        assert_eq!(state.adapters.len(), 1);
        let hci0 = &state.adapters[0];
        assert_eq!((hci0.address, hci0.alias.as_str()), (adapter(), "laptop"));
        assert!(hci0.powered && !hci0.discovering);
        let order: Vec<DeviceId> = state.devices.iter().map(|device| device.id).collect();
        assert_eq!(order, [id(HEADPHONES), id(KEYBOARD), id(PHONE), id(BEACON)]);

        let headphones = &state.devices[0];
        assert_eq!(headphones.kind, DeviceKind::Headphones);
        assert!(headphones.connected && headphones.paired && headphones.trusted);
        assert_eq!(headphones.battery, Some(80));
        assert_eq!(headphones.rssi, None);
        let beacon = &state.devices[3];
        assert_eq!(beacon.name, None);
        assert_eq!(beacon.alias, "AA-00-00-00-00-04");
        assert!(!state.discovering);
        assert_eq!(state.request, None);
        drop(bluez);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn nothing_follows_the_objects_or_registers_while_no_window_needs_them() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.reach(&Availability::Available).await;
        let first = state(&running);
        assert!(
            first.adapters[0].powered,
            "the start reads the objects once"
        );
        running.snapshot.borrow_and_update();

        bluez
            .set(HCI0, ADAPTER1, "Powered", Prop::Bool(false))
            .await;
        bluez
            .set(KEYBOARD, DEVICE1, "Connected", Prop::Bool(true))
            .await;
        assert!(
            timeout(QUIET, running.snapshot.changed()).await.is_err(),
            "nobody reads, so nothing is followed"
        );
        bluez.assert_no_call_starting("RegisterAgent").await;
        bluez.assert_no_call_starting("StartDiscovery").await;

        // a window that reads brings the state up to date
        running.mailbox.demand(wants(OBJECTS));
        until(&mut running.snapshot, |state| {
            !state.adapters[0].powered
                && find(state, id(KEYBOARD)).is_some_and(|device| device.connected)
        })
        .await;
        // and a window that stops reading stops following
        running.mailbox.demand(wants(Wanting::default()));
        running.settled().await;
        running.snapshot.borrow_and_update();
        bluez.set(HCI0, ADAPTER1, "Powered", Prop::Bool(true)).await;
        assert!(timeout(QUIET, running.snapshot.changed()).await.is_err());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn changes_and_batteries_are_read_again() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        bluez
            .set(HEADPHONES, BATTERY1, "Percentage", Prop::Byte(75))
            .await;
        device_until(&mut running, HEADPHONES, |device| {
            device.battery == Some(75)
        })
        .await;

        bluez
            .set(KEYBOARD, DEVICE1, "Connected", Prop::Bool(true))
            .await;
        bluez
            .add(KEYBOARD, BATTERY1, vec![("Percentage", Prop::Byte(20))])
            .await;
        let state = until(&mut running.snapshot, |state| {
            find(state, id(KEYBOARD)).is_some_and(|device| device.battery == Some(20))
        })
        .await;
        // connected devices first, then by alias
        assert_eq!(state.devices[0].id, id(HEADPHONES));
        assert_eq!(state.devices[1].id, id(KEYBOARD));
        assert!(state.devices[1].connected);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_device_found_while_discovering_appears_and_discovery_stops_when_unwanted() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;
        bluez
            .assert_not_called("StartDiscovery /org/bluez/hci0")
            .await;

        running.mailbox.demand(wants(DISCOVERING));
        bluez.called("SetDiscoveryFilter /org/bluez/hci0").await;
        bluez.called("StartDiscovery /org/bluez/hci0").await;
        until(&mut running.snapshot, |state| state.discovering).await;

        let (path, interface, mut properties) =
            device(SPEAKER, Some("Speaker"), "audio-card", false, false);
        properties.push(("RSSI", Prop::Short(-70)));
        bluez.add(path, interface, properties).await;
        let speaker = device_until(&mut running, SPEAKER, |_| true).await;
        assert_eq!(speaker.rssi, Some(-70));
        assert_eq!(speaker.kind, DeviceKind::Speaker);

        running.mailbox.demand(wants(OBJECTS));
        bluez.called("StopDiscovery /org/bluez/hci0").await;
        until(&mut running.snapshot, |state| !state.discovering).await;
        bluez.invalidate(SPEAKER, DEVICE1, "RSSI").await;
        device_until(&mut running, SPEAKER, |device| device.rssi.is_none()).await;

        // BlueZ forgets a device it no longer sees
        bluez.remove(SPEAKER).await;
        until(&mut running.snapshot, |state| {
            find(state, id(SPEAKER)).is_none()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_devices_advertisement_chatter_costs_no_read_and_changes_no_state() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| state.devices.len() == 4).await;

        // what a device sends with nearly every advertisement while discovering: changed values,
        // and an invalidation
        for count in 0..5 {
            bluez
                .set(PHONE, DEVICE1, "ManufacturerData", Prop::Byte(count))
                .await;
        }
        bluez
            .set(PHONE, DEVICE1, "ServiceData", Prop::Short(1))
            .await;
        bluez.invalidate(PHONE, DEVICE1, "ServiceData").await;
        assert!(
            timeout(QUIET, running.snapshot.changed()).await.is_err(),
            "the state didn't change"
        );
        bluez.assert_no_call_starting("GetAll").await;

        // a property that is shown gets through, by its value
        bluez.set(PHONE, DEVICE1, "RSSI", Prop::Short(-50)).await;
        let phone = device_until(&mut running, PHONE, |device| device.rssi == Some(-50)).await;
        assert_eq!(phone.alias, "Phone");
        bluez.assert_no_call_starting("GetAll").await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn discovery_stops_when_the_service_stops() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(DISCOVERING));
        running.reach(&Availability::Available).await;

        bluez.called("StartDiscovery /org/bluez/hci0").await;
        until(&mut running.snapshot, |state| state.discovering).await;
        running.shutdown().await;
        bluez.called("StopDiscovery /org/bluez/hci0").await;
    })
    .await;
}

#[tokio::test]
async fn discovery_still_starting_when_the_service_stops_is_stopped() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.script(
            "StartDiscovery",
            HCI0,
            vec![Script::SlowReply(Duration::from_millis(200))],
        );
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(DISCOVERING));
        running.reach(&Availability::Available).await;

        bluez.called("StartDiscovery /org/bluez/hci0").await;
        // BlueZ's property change comes before the call's reply
        until(&mut running.snapshot, |state| state.discovering).await;
        running.shutdown().await;
        bluez.called("StopDiscovery /org/bluez/hci0").await;
    })
    .await;
}

#[tokio::test]
async fn a_failed_discovery_is_asked_again_once_wanted_anew() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.script(
            "StartDiscovery",
            HCI0,
            vec![Script::Fail(
                "org.bluez.Error.NotReady",
                "Resource Not Ready",
            )],
        );
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(DISCOVERING));
        running.reach(&Availability::Available).await;

        bluez.called("StartDiscovery /org/bluez/hci0").await;
        running.settled().await;
        assert!(!state(&running).discovering);

        // asked anew once a panel closes and opens again
        running.mailbox.demand(wants(OBJECTS));
        running.settled().await;
        running.mailbox.demand(wants(DISCOVERING));
        bluez.called("StartDiscovery /org/bluez/hci0").await;
        until(&mut running.snapshot, |state| state.discovering).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn devices_connect_and_disconnect() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        let key = running.call(connect(KEYBOARD, true));
        bluez.called(&format!("Connect {KEYBOARD}")).await;
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        device_until(&mut running, KEYBOARD, |device| device.connected).await;

        let key = running.call(connect(HEADPHONES, false));
        bluez.called(&format!("Disconnect {HEADPHONES}")).await;
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        device_until(&mut running, HEADPHONES, |device| !device.connected).await;

        // a device that is as asked is done at once, with no call
        let key = running.call(connect(KEYBOARD, true));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        bluez.assert_no_call_starting("Connect").await;

        // an id that isn't a device's, or of one that isn't there, fails its attempt
        for device_id in [
            "nonsense".to_owned(),
            format!("{ADAPTER}/AA:00:00:00:00:99"),
        ] {
            let key = running.call(SetConnected {
                device_id,
                connected: true,
            });
            assert_eq!(
                running
                    .attempt_ended(&key)
                    .await
                    .failure::<BluetoothFailureReason>()
                    .map(|failure| failure.reason),
                Some(BluetoothFailureReason::NotFound)
            );
        }
        bluez.assert_no_call_starting("Connect").await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_action_on_an_object_nobody_reads_still_goes_out() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(connect(KEYBOARD, true));
        bluez.called(&format!("Connect {KEYBOARD}")).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_device_that_doesnt_answer_is_tried_again_and_then_fails_unreachable() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;
        let page_timeout = Script::Fail("org.bluez.Error.Failed", "br-connection-page-timeout");

        bluez.script("Connect", KEYBOARD, vec![page_timeout.clone()]);
        let key = running.call(connect(KEYBOARD, true));
        bluez.called(&format!("Connect {KEYBOARD}")).await;
        bluez.called(&format!("Connect {KEYBOARD}")).await;
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        device_until(&mut running, KEYBOARD, |device| device.connected).await;

        bluez.script(
            "Connect",
            HEADPHONES,
            vec![page_timeout.clone(), page_timeout.clone()],
        );
        let key = running.call(connect(HEADPHONES, false));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        device_until(&mut running, HEADPHONES, |device| !device.connected).await;
        let key = running.call(connect(HEADPHONES, true));
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<BluetoothFailureReason>()
                .map(|failure| failure.reason),
            Some(BluetoothFailureReason::Unreachable)
        );
        assert_eq!(
            value.failed.map(|failed| failed.detail).as_deref(),
            Some("org.bluez.Error.Failed: br-connection-page-timeout")
        );
        assert!(
            !state(&running)
                .devices
                .iter()
                .any(|device| device.id == id(HEADPHONES) && device.connected)
        );

        // the next attempt replaces it
        let key = running.call(connect(HEADPHONES, true));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        device_until(&mut running, HEADPHONES, |device| device.connected).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_slow_device_holds_up_neither_another_device_nor_the_same_ones_other_operation() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        // pairing waits for the user's answer to the passkey
        running.mailbox.act(pair_with(PHONE));
        let request = request_until(&mut running).await;
        running.mailbox.act(connect(KEYBOARD, true));
        bluez.called(&format!("Connect {KEYBOARD}")).await;
        running.mailbox.act(SetTrusted {
            device_id: id(PHONE).to_string(),
            trusted: true,
        });
        bluez
            .called(&format!("Set Trusted=Bool(true) {PHONE}"))
            .await;
        running.mailbox.act(Reject {
            request_id: answer_id(&request),
        });
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn pairing_asks_to_confirm_the_passkey_then_trusts_and_connects() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;
        bluez.called("RegisterAgent KeyboardDisplay").await;
        bluez.called("RequestDefaultAgent /org/bluez").await;

        let key = running.call(pair_with(PHONE));
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        let request = state.request.clone().unwrap();
        assert_eq!(request.device, id(PHONE));
        assert_eq!(request.alias, "Phone");
        assert_eq!(request.kind, RequestKind::Confirm { passkey: PASSKEY });
        assert_eq!(
            running.attempts.read(&key),
            AttemptValue::BUSY,
            "busy while the question waits"
        );

        running.mailbox.act(Accept {
            request_id: answer_id(&request),
        });
        bluez
            .called(&format!("Set Trusted=Bool(true) {PHONE}"))
            .await;
        bluez.called(&format!("Connect {PHONE}")).await;
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        let phone = device_until(&mut running, PHONE, |device| device.connected).await;
        assert!(phone.paired && phone.bonded && phone.trusted);
        assert_eq!(state_request(&running), None);
        running.shutdown().await;
    })
    .await;
}

fn state_request(running: &Running) -> Option<atria_bluetooth::AgentRequest> {
    state(running).request
}

#[tokio::test]
async fn a_rejected_passkey_fails_the_pairing() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        let key = running.call(pair_with(PHONE));
        let request = request_until(&mut running).await;
        // an answer to another question changes nothing
        running.mailbox.act(Accept {
            request_id: (request.id.0 + 1).to_string(),
        });
        running.mailbox.act(Reject {
            request_id: answer_id(&request),
        });
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<BluetoothFailureReason>()
                .map(|failure| failure.reason),
            Some(BluetoothFailureReason::Rejected)
        );
        let phone = device_until(&mut running, PHONE, |_| true).await;
        assert!(!phone.paired);
        assert_eq!(state_request(&running), None);
        bluez.assert_not_called(&format!("Connect {PHONE}")).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_passkey_shown_to_type_is_one_question_that_ends_with_the_pairing() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.pairing(PHONE, Pairing::DisplayPasskey);
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        let key = running.call(pair_with(PHONE));
        let state = until(&mut running.snapshot, |state| {
            state.request.as_ref().is_some_and(|request| {
                matches!(request.kind, RequestKind::DisplayPasskey { entered: 3, .. })
            })
        })
        .await;
        let request = state.request.clone().unwrap();
        assert_eq!(
            request.kind,
            RequestKind::DisplayPasskey {
                passkey: 42,
                entered: 3
            }
        );
        // BlueZ showed it twice, as the digits were typed: still the first question
        assert_eq!(request.id.0, 1);

        bluez.typed(PHONE, true).await;
        bluez
            .called(&format!("Set Trusted=Bool(true) {PHONE}"))
            .await;
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        device_until(&mut running, PHONE, |device| {
            device.paired && device.connected
        })
        .await;
        assert_eq!(state_request(&running), None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn rejecting_a_passkey_shown_to_type_cancels_the_pairing() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.pairing(PHONE, Pairing::DisplayPasskey);
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        let key = running.call(pair_with(PHONE));
        let request = request_until(&mut running).await;
        running.mailbox.act(Reject {
            request_id: answer_id(&request),
        });
        bluez.called(&format!("CancelPairing {PHONE}")).await;
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<BluetoothFailureReason>()
                .map(|failure| failure.reason),
            Some(BluetoothFailureReason::Cancelled)
        );
        assert_eq!(state_request(&running), None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn closing_a_passkey_shown_to_type_leaves_the_pairing_to_finish() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.pairing(PHONE, Pairing::DisplayPasskey);
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        running.mailbox.act(pair_with(PHONE));
        let request = request_until(&mut running).await;
        running.mailbox.act(Accept {
            request_id: answer_id(&request),
        });
        running.settled().await;
        assert_eq!(state_request(&running), None);
        bluez
            .assert_no_call_starting(&format!("CancelPairing {PHONE}"))
            .await;
        bluez.typed(PHONE, true).await;
        device_until(&mut running, PHONE, |device| device.paired).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn bluez_cancelling_a_question_ends_it_and_the_agent_answers_cancelled() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        let key = running.call(pair_with(PHONE));
        request_until(&mut running).await;
        bluez.cancel_agent().await;
        until(&mut running.snapshot, |state| state.request.is_none()).await;
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<BluetoothFailureReason>()
                .map(|failure| failure.reason),
            Some(BluetoothFailureReason::Cancelled)
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_passkey_the_device_shows_is_typed_into_the_agent() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.pairing(PHONE, Pairing::EnterPasskey);
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        running.mailbox.act(pair_with(PHONE));
        let request = request_until(&mut running).await;
        assert_eq!(request.kind, RequestKind::EnterPasskey);
        // what BlueZ would refuse isn't sent, and the question stays
        for typed in ["", "1234567", "12a4"] {
            running.mailbox.act(EnterPasskey {
                request_id: answer_id(&request),
                passkey: typed.into(),
            });
        }
        running.settled().await;
        assert_eq!(state_request(&running), Some(request.clone()));

        running.mailbox.act(EnterPasskey {
            request_id: answer_id(&request),
            passkey: " 123456 ".into(),
        });
        bluez.called(&format!("Connect {PHONE}")).await;
        device_until(&mut running, PHONE, |device| device.paired).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_wrong_passkey_fails_the_pairing() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.pairing(PHONE, Pairing::EnterPasskey);
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        let key = running.call(pair_with(PHONE));
        let request = request_until(&mut running).await;
        running.mailbox.act(EnterPasskey {
            request_id: answer_id(&request),
            passkey: "000001".into(),
        });
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<BluetoothFailureReason>()
                .map(|failure| failure.reason),
            Some(BluetoothFailureReason::AuthenticationFailed)
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_empty_pin_code_leaves_the_question_open_for_another_try() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.pairing(PHONE, Pairing::Pin);
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;

        let key = running.call(pair_with(PHONE));
        let request = request_until(&mut running).await;
        assert_eq!(request.kind, RequestKind::EnterPinCode);
        // a stray Enter doesn't cost a new pairing
        for typed in ["", "12345678901234567", "häj"] {
            running.mailbox.act(EnterPinCode {
                request_id: answer_id(&request),
                pin_code: typed.into(),
            });
        }
        running.settled().await;
        assert_eq!(state_request(&running), Some(request.clone()));
        assert_eq!(
            running.attempts.read(&key),
            AttemptValue::BUSY,
            "the pairing waits"
        );

        running.mailbox.act(EnterPinCode {
            request_id: answer_id(&request),
            pin_code: "0000".into(),
        });
        bluez.called(&format!("Connect {PHONE}")).await;
        device_until(&mut running, PHONE, |device| device.paired).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_question_about_a_device_not_announced_yet_shows_once_it_is() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| state.devices.len() == 4).await;
        // the agent is registered by now: the fake knows it
        timeout(PATIENCE, async {
            while bluez.shared.agent.lock().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let asked = bluez.ask_agent("RequestConfirmation", LATER, 5);
        running.settled().await;
        assert_eq!(state_request(&running), None, "the device isn't there yet");

        let (path, interface, properties) = device(LATER, Some("Later"), "phone", false, false);
        bluez.add(path, interface, properties).await;
        let request = request_until(&mut running).await;
        assert_eq!(
            (request.device, &request.kind),
            (id(LATER), &RequestKind::Confirm { passkey: 5 })
        );
        running.mailbox.act(Accept {
            request_id: answer_id(&request),
        });
        timeout(PATIENCE, asked).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_device_that_goes_ends_the_question_about_it() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| state.devices.len() == 4).await;
        timeout(PATIENCE, async {
            while bluez.shared.agent.lock().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let asked = bluez.ask_agent("RequestConfirmation", PHONE, 5);
        request_until(&mut running).await;
        bluez.remove(PHONE).await;
        until(&mut running.snapshot, |state| state.request.is_none()).await;
        let reply = timeout(PATIENCE, asked).await.unwrap().unwrap();
        assert_matches!(
            reply,
            Err(zbus::Error::MethodError(ref name, _, _))
                if name.as_str() == "org.bluez.Error.Canceled"
        );
        running.shutdown().await;
    })
    .await;
}

fn rejected_by(reply: &zbus::Result<Message>, error: &str) -> bool {
    matches!(reply, Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == error)
}

/// What a device that starts the pairing or the service gets from the agent: Ok only for an accept.
#[tokio::test]
async fn a_device_that_asks_for_authorization_is_never_let_through_without_an_accept() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(PAIRING));
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| state.devices.len() == 4).await;
        timeout(PATIENCE, async {
            while bluez.shared.agent.lock().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let uuid = "0000110b-0000-1000-8000-00805f9b34fb".to_owned();
        // one question at a time: a second replaces the first
        let ask = |method: &'static str| match method {
            "AuthorizeService" => {
                bluez.ask_agent_with(method, (ObjectPath::try_from(PHONE).unwrap(), uuid.clone()))
            }
            _ => bluez.ask_agent_with(method, (ObjectPath::try_from(PHONE).unwrap(),)),
        };
        let methods = ["RequestAuthorization", "AuthorizeService"];

        // rejected
        for method in methods {
            let asked = ask(method);
            let request = request_until(&mut running).await;
            running.mailbox.act(Reject {
                request_id: answer_id(&request),
            });
            let reply = timeout(PATIENCE, asked).await.unwrap().unwrap();
            assert!(
                rejected_by(&reply, "org.bluez.Error.Rejected"),
                "{method}: {reply:?}"
            );
            until(&mut running.snapshot, |state| state.request.is_none()).await;
        }

        // unanswered, as BlueZ cancels the question
        for method in methods {
            let asked = ask(method);
            request_until(&mut running).await;
            let cancel = bluez.ask_agent_with("Cancel", ());
            timeout(PATIENCE, cancel).await.unwrap().unwrap().unwrap();
            let reply = timeout(PATIENCE, asked).await.unwrap().unwrap();
            assert!(
                rejected_by(&reply, "org.bluez.Error.Canceled"),
                "{method}: {reply:?}"
            );
            until(&mut running.snapshot, |state| state.request.is_none()).await;
        }

        // only an accept lets it through
        for method in methods {
            let asked = ask(method);
            let request = request_until(&mut running).await;
            running.mailbox.act(Accept {
                request_id: answer_id(&request),
            });
            let reply = timeout(PATIENCE, asked).await.unwrap().unwrap();
            assert!(reply.is_ok(), "{method}: {reply:?}");
            until(&mut running.snapshot, |state| state.request.is_none()).await;
        }
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_agent_is_registered_while_placed_and_taken_back_after() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;
        bluez.assert_no_call_starting("RegisterAgent").await;

        running.mailbox.demand(wants(PAIRING));
        bluez.called("RegisterAgent KeyboardDisplay").await;
        running.mailbox.act(pair_with(PHONE));
        request_until(&mut running).await;

        running.mailbox.demand(wants(OBJECTS));
        bluez.called("UnregisterAgent").await;
        until(&mut running.snapshot, |state| state.request.is_none()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_adapter_turns_off_and_on_and_discovery_waits_for_it() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: false,
        });
        bluez
            .called("Set Powered=Bool(false) /org/bluez/hci0")
            .await;
        until(&mut running.snapshot, |state| !state.adapters[0].powered).await;

        running.mailbox.demand(wants(DISCOVERING));
        bluez
            .assert_not_called("StartDiscovery /org/bluez/hci0")
            .await;

        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: true,
        });
        bluez.called("Set Powered=Bool(true) /org/bluez/hci0").await;
        bluez.called("StartDiscovery /org/bluez/hci0").await;
        until(&mut running.snapshot, |state| {
            state.adapters[0].powered && state.discovering
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_adapter_becomes_visible_and_hidden_again() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;
        assert!(!state(&running).adapters[0].discoverable);

        running.mailbox.act(SetDiscoverable {
            adapter_id: adapter_id(),
            discoverable: true,
        });
        bluez
            .called("Set Discoverable=Bool(true) /org/bluez/hci0")
            .await;
        until(&mut running.snapshot, |state| {
            state.adapters[0].discoverable
        })
        .await;

        running.mailbox.act(SetDiscoverable {
            adapter_id: adapter_id(),
            discoverable: false,
        });
        bluez
            .called("Set Discoverable=Bool(false) /org/bluez/hci0")
            .await;
        until(&mut running.snapshot, |state| {
            !state.adapters[0].discoverable
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn hiding_the_adapter_while_the_call_that_showed_it_waits_for_its_reply_is_sent() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.script(
            "Set Discoverable",
            HCI0,
            vec![Script::SlowReply(Duration::from_millis(500))],
        );
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetDiscoverable {
            adapter_id: adapter_id(),
            discoverable: true,
        });
        // BlueZ's change signal comes before the reply
        until(&mut running.snapshot, |state| {
            state.adapters[0].discoverable
        })
        .await;
        running.mailbox.act(SetDiscoverable {
            adapter_id: adapter_id(),
            discoverable: false,
        });
        bluez
            .called("Set Discoverable=Bool(false) /org/bluez/hci0")
            .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn distrusting_a_device_while_the_call_that_trusted_it_waits_for_its_reply_is_sent() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        bluez.script(
            "Set Trusted",
            PHONE,
            vec![Script::SlowReply(Duration::from_millis(500))],
        );
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        for trusted in [true, false] {
            running.mailbox.act(SetTrusted {
                device_id: id(PHONE).to_string(),
                trusted,
            });
            if trusted {
                bluez
                    .called(&format!("Set Trusted=Bool(true) {PHONE}"))
                    .await;
            }
        }
        bluez
            .called(&format!("Set Trusted=Bool(false) {PHONE}"))
            .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_adapter_that_is_off_stays_hidden_when_asked_to_be_visible() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, vec![hci0(false)]).await;
        bluez.script(
            "Set Discoverable",
            HCI0,
            vec![Script::Fail(
                "org.bluez.Error.NotReady",
                "Resource Not Ready",
            )],
        );
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetDiscoverable {
            adapter_id: adapter_id(),
            discoverable: true,
        });
        bluez
            .called("Set Discoverable=Bool(true) /org/bluez/hci0")
            .await;
        // the refusal is logged; the state stays BlueZ's
        assert!(!state(&running).adapters[0].discoverable);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn forgetting_removes_the_device() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        running.mailbox.act(Forget {
            device_id: id(KEYBOARD).to_string(),
        });
        bluez.called(&format!("RemoveDevice {KEYBOARD}")).await;
        until(&mut running.snapshot, |state| {
            find(state, id(KEYBOARD)).is_none()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn bluez_restarting_is_followed_and_what_the_windows_want_is_wanted_again() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(Wanting {
            agent: true,
            discovery: true,
            ..OBJECTS
        }));
        running.reach(&Availability::Available).await;
        bluez.called("RegisterAgent KeyboardDisplay").await;
        bluez.called("StartDiscovery /org/bluez/hci0").await;

        bluez.stop().await;
        running.until_unavailable().await;

        let mut bluez = FakeBluez::start(
            &bus,
            vec![
                hci0(true),
                device(KEYBOARD, Some("Keyboard"), "input-keyboard", true, true),
            ],
        )
        .await;
        running.reach(&Availability::Available).await;
        let state = until(&mut running.snapshot, |state| state.devices.len() == 1).await;
        assert_eq!(state.devices[0].id, id(KEYBOARD));
        assert!(state.devices[0].connected);
        bluez.called("RegisterAgent KeyboardDisplay").await;
        bluez.called("StartDiscovery /org/bluez/hci0").await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn no_bluez_is_unavailable_until_it_starts() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.until_unavailable().await;

        let _bluez = FakeBluez::start(&bus, a_laptop()).await;
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| state.devices.len() == 4).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn no_adapter_is_unavailable_until_one_appears() {
    local(async {
        let bus = PrivateBus::start();
        let bluez = FakeBluez::start(&bus, Vec::new()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.until_unavailable().await;

        let (path, interface, properties) = hci0(true);
        bluez.add(path, interface, properties).await;
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| state.adapters.len() == 1).await;

        // and once the last one goes again
        bluez.remove(HCI0).await;
        running.until_unavailable().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_radios_block_is_read_only_while_a_window_reads_it() {
    local(async {
        let bus = PrivateBus::start();
        let _bluez = FakeBluez::start(&bus, vec![hci0(false)]).await;
        let rfkill = FakeRfkill::new();
        let mut running = start(&bus, rfkill.source());
        let mut radio = rfkill.opened().await;
        running.reach(&Availability::Available).await;
        running.snapshot.borrow_and_update();

        radio
            .write_all(&rfkill_event(0, RFKILL_ADD, true, false))
            .await
            .unwrap();
        // another type's radio doesn't count
        let mut wlan = rfkill_event(1, RFKILL_ADD, true, true);
        wlan[4] = 1;
        radio.write_all(&wlan).await.unwrap();
        assert!(
            timeout(QUIET, running.snapshot.changed()).await.is_err(),
            "nobody reads the block"
        );

        running.mailbox.demand(wants(Wanting {
            rfkill: true,
            ..Wanting::default()
        }));
        let state = until(&mut running.snapshot, |state| {
            state.rfkill.is_some_and(|rfkill| rfkill.soft_blocked)
        })
        .await;
        assert_eq!(
            state.rfkill,
            Some(Rfkill {
                soft_blocked: true,
                hard_blocked: false,
                can_unblock: true,
            })
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn turning_on_a_soft_blocked_radio_lifts_the_block_first() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, vec![hci0(false)]).await;
        let rfkill = FakeRfkill::new();
        let mut running = start(&bus, rfkill.source());
        let mut radio = rfkill.opened().await;
        radio
            .write_all(&rfkill_event(0, RFKILL_ADD, true, false))
            .await
            .unwrap();
        running.mailbox.demand(wants(Wanting {
            rfkill: true,
            ..OBJECTS
        }));
        until(&mut running.snapshot, |state| {
            state.rfkill.is_some_and(|rfkill| rfkill.soft_blocked)
        })
        .await;

        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: true,
        });
        let mut written = [0; 8];
        timeout(PATIENCE, radio.read_exact(&mut written))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(written[4..], [2, RFKILL_CHANGE_ALL, 0, 0]);
        radio
            .write_all(&rfkill_event(0, RFKILL_CHANGE, false, false))
            .await
            .unwrap();
        bluez.called("Set Powered=Bool(true) /org/bluez/hci0").await;
        until(&mut running.snapshot, |state| {
            state.adapters[0].powered && state.rfkill.is_some_and(|rfkill| !rfkill.soft_blocked)
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_last_power_value_asked_is_the_last_one_written() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, vec![hci0(true)]).await;
        let rfkill = FakeRfkill::new();
        let mut running = start(&bus, rfkill.source());
        let mut radio = rfkill.opened().await;
        running.reach(&Availability::Available).await;
        radio
            .write_all(&rfkill_event(0, RFKILL_ADD, true, false))
            .await
            .unwrap();

        // a double click: on waits for the block to lift, off must not overtake it
        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: true,
        });
        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: false,
        });
        bluez
            .called("Set Powered=Bool(false) /org/bluez/hci0")
            .await;
        bluez
            .assert_not_called("Set Powered=Bool(true) /org/bluez/hci0")
            .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_block_nobody_reads_is_still_found_and_lifted() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, vec![hci0(false)]).await;
        let rfkill = FakeRfkill::new();
        let mut running = start(&bus, rfkill.source());
        let mut radio = rfkill.opened().await;
        running.reach(&Availability::Available).await;
        radio
            .write_all(&rfkill_event(0, RFKILL_ADD, true, false))
            .await
            .unwrap();

        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: true,
        });
        let mut written = [0; 8];
        timeout(PATIENCE, radio.read_exact(&mut written))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(written[4..], [2, RFKILL_CHANGE_ALL, 0, 0]);
        bluez.called("Set Powered=Bool(true) /org/bluez/hci0").await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_rfkill_that_cant_be_written_keeps_the_adapter_off_and_shows_the_block() {
    if fs::metadata("/proc/self").is_ok_and(|own| own.uid() == 0) {
        eprintln!("skipped: root writes a read-only file, so the rfkill device can't be refused");
        return;
    }
    local(async {
        let dir = TempDir::new().unwrap();
        let fifo = dir.path().join("rfkill");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        // the kernel's side, opened before the device becomes read-only for the service
        let mut kernel = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        fs::set_permissions(&fifo, fs::Permissions::from_mode(0o444)).unwrap();
        std::io::Write::write_all(&mut kernel, &rfkill_event(0, RFKILL_ADD, true, false)).unwrap();

        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, vec![hci0(false)]).await;
        bluez.script(
            "Set Powered",
            HCI0,
            vec![Script::Fail(
                "org.bluez.Error.Blocked",
                "Blocked through rfkill",
            )],
        );
        let mut running = start(&bus, RfkillSource::Device(fifo));
        running.mailbox.demand(wants(Wanting {
            rfkill: true,
            ..OBJECTS
        }));
        let shown = until(&mut running.snapshot, |state| state.rfkill.is_some()).await;
        assert_eq!(
            shown.rfkill,
            Some(Rfkill {
                soft_blocked: true,
                hard_blocked: false,
                can_unblock: false,
            })
        );

        running.mailbox.act(SetPowered {
            adapter_id: adapter_id(),
            powered: true,
        });
        bluez.called("Set Powered=Bool(true) /org/bluez/hci0").await;
        // the refusal is logged; the block it can't lift stays shown
        assert!(!state(&running).adapters[0].powered);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_adapter_is_renamed_and_an_empty_alias_restores_its_name() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        // as it is: nothing goes out (asked while no call runs, since one that runs is overridden)
        running.mailbox.act(SetAlias {
            adapter_id: adapter_id(),
            alias: "laptop".into(),
        });
        bluez.assert_no_call_starting("Set Alias").await;

        running.mailbox.act(SetAlias {
            adapter_id: adapter_id(),
            alias: "desk".into(),
        });
        bluez
            .called("Set Alias=Text(\"desk\") /org/bluez/hci0")
            .await;
        until(&mut running.snapshot, |state| {
            state.adapters[0].alias == "desk"
        })
        .await;

        running.mailbox.act(SetAlias {
            adapter_id: adapter_id(),
            alias: String::new(),
        });
        bluez.called("Set Alias=Text(\"\") /org/bluez/hci0").await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_devices_blocked_is_set_once() {
    local(async {
        let bus = PrivateBus::start();
        let mut bluez = FakeBluez::start(&bus, a_laptop()).await;
        let mut running = no_rfkill(&bus);
        running.mailbox.demand(wants(OBJECTS));
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetBlocked {
            device_id: id(PHONE).to_string(),
            blocked: true,
        });
        bluez
            .called(&format!("Set Blocked=Bool(true) {PHONE}"))
            .await;
        device_until(&mut running, PHONE, |device| device.blocked).await;
        running.mailbox.act(SetBlocked {
            device_id: id(PHONE).to_string(),
            blocked: true,
        });
        bluez.assert_no_call_starting("Set Blocked").await;
        running.shutdown().await;
    })
    .await;
}
