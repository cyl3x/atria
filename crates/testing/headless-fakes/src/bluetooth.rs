//! A fake BlueZ on the system bus: one adapter and its devices behind BlueZ's object manager, and
//! its agent manager. Discovery finds the devices in range that BlueZ doesn't know yet, one after
//! another; connecting and pairing take a moment, and a device out of range fails them with
//! BlueZ's page timeout. Pairing asks the registered agent in the way the device pairs (confirming
//! a passkey, showing one, typing one, a PIN, or nothing at all), and a device's battery shows
//! while it's connected. Discovery and the agent end when the client that owns them leaves the
//! bus, as BlueZ's do.

use std::future::Future;

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tracing::debug;
use zbus::message::Type;
use zbus::{
    DynamicType, MatchRule, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
};

use crate::Error;
use crate::bus::{
    self, Call, INVALID_ARGS, Method, PROPERTIES, Props, Reply, Served, Spec, Tree, path_value,
    props,
};
use crate::control::{Fake, Part, Registry};

const BLUEZ: &str = "org.bluez";
const BLUEZ_PATH: &str = "/org/bluez";
const ADAPTER_PATH: &str = "/org/bluez/hci0";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const BATTERY: &str = "org.bluez.Battery1";
const AGENT_MANAGER: &str = "org.bluez.AgentManager1";
const AGENT: &str = "org.bluez.Agent1";

const NOT_READY: &str = "org.bluez.Error.NotReady";
const IN_PROGRESS: &str = "org.bluez.Error.InProgress";
const ALREADY_EXISTS: &str = "org.bluez.Error.AlreadyExists";
const ALREADY_CONNECTED: &str = "org.bluez.Error.AlreadyConnected";
const NOT_CONNECTED: &str = "org.bluez.Error.NotConnected";
const DOES_NOT_EXIST: &str = "org.bluez.Error.DoesNotExist";
const FAILED: &str = "org.bluez.Error.Failed";
const CONNECTION_ATTEMPT_FAILED: &str = "org.bluez.Error.ConnectionAttemptFailed";
const AUTHENTICATION_FAILED: &str = "org.bluez.Error.AuthenticationFailed";
const AUTHENTICATION_REJECTED: &str = "org.bluez.Error.AuthenticationRejected";
const AUTHENTICATION_CANCELED: &str = "org.bluez.Error.AuthenticationCanceled";
const AUTHENTICATION_TIMEOUT: &str = "org.bluez.Error.AuthenticationTimeout";

const CONNECTING: Duration = Duration::from_secs(1);
const DISCONNECTING: Duration = Duration::from_millis(300);
/// How long a device out of range is paged before BlueZ gives up; shorter than the real 5 s.
const PAGE_TIMEOUT: Duration = Duration::from_millis(2500);
/// How long someone takes to type a passkey on the device.
const TYPING: Duration = Duration::from_secs(3);
/// How long BlueZ waits for the agent's answer.
const AGENT_TIMEOUT: Duration = Duration::from_secs(30);

/// The `[bluetooth]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    #[serde(default = "headless")]
    name: String,
    #[serde(default = "adapter_address")]
    address: String,
    #[serde(default = "bus::yes")]
    powered: bool,
    #[serde(default)]
    discoverable: bool,
    #[serde(default, rename = "device")]
    devices: Vec<DeviceScenario>,
}

fn headless() -> String {
    "headless".to_owned()
}

fn adapter_address() -> String {
    "00:1A:7D:DA:71:13".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a device's state as BlueZ has it, one flag each"
)]
struct DeviceScenario {
    address: String,
    /// What the device calls itself; without, BlueZ shows its address.
    name: Option<String>,
    /// Its kind as BlueZ names it, such as `audio-headset`, `input-keyboard`, or `phone`.
    icon: Option<String>,
    #[serde(default)]
    paired: bool,
    /// Trusted; as paired without.
    trusted: Option<bool>,
    #[serde(default)]
    connected: bool,
    /// Whether BlueZ has it from the start; paired and connected ones it always has.
    #[serde(default)]
    known: bool,
    /// Whether it answers; out of range, connecting and pairing time out.
    #[serde(default = "bus::yes")]
    in_range: bool,
    /// Its battery in percent, shown while it's connected.
    battery: Option<u8>,
    #[serde(default)]
    pairing: Pairing,
    /// What pairing takes: the PIN, or for `enter-passkey` the passkey the device shows.
    #[serde(default = "zeros")]
    pin: String,
    /// Signal strength in dBm while discovering.
    #[serde(default = "middling")]
    rssi: i16,
    /// Seconds into discovery when it shows, for one BlueZ doesn't know.
    #[serde(default = "a_moment")]
    discovered_after: f64,
}

fn zeros() -> String {
    "0000".to_owned()
}

fn middling() -> i16 {
    -60
}

fn a_moment() -> f64 {
    1.5
}

/// How a device pairs, by what it can show and take.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Pairing {
    /// Neither display nor keys, as headsets: no question.
    #[default]
    JustWorks,
    /// Both show a passkey, as phones: the agent confirms it.
    Confirm,
    /// The agent shows a passkey to type on the device, as keyboards.
    DisplayPasskey,
    /// The device shows a passkey to type into the agent.
    EnterPasskey,
    /// A PIN, as devices from before Bluetooth 2.1.
    Pin,
}

#[derive(Debug)]
struct Adapter {
    address: String,
    name: String,
    alias: String,
    powered: bool,
    discoverable: bool,
    pairable: bool,
}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a device's state as BlueZ has it, one flag each"
)]
struct Device {
    address: String,
    name: Option<String>,
    alias: Option<String>,
    icon: Option<String>,
    paired: bool,
    trusted: bool,
    blocked: bool,
    connected: bool,
    known: bool,
    in_range: bool,
    battery: Option<u8>,
    pairing: Pairing,
    pin: String,
    rssi: i16,
    discovered_after: f64,
    /// Connecting or pairing.
    busy: bool,
    /// Ends the pairing under way.
    cancel: Option<oneshot::Sender<()>>,
}

impl Device {
    fn path(&self) -> String {
        format!("{ADAPTER_PATH}/dev_{}", self.address.replace(':', "_"))
    }

    /// The passkey for this device's pairing, made up from its address.
    fn passkey(&self) -> u32 {
        self.address.bytes().fold(7_u32, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(u32::from(byte))
        }) % 1_000_000
    }
}

/// The pairing agent a client registered: its unique name and object path.
#[derive(Debug, Clone)]
struct Agent {
    owner: String,
    path: String,
}

#[derive(Debug)]
pub(crate) struct Model {
    adapter: Adapter,
    devices: Vec<Device>,
    agent: Option<Agent>,
    /// The client whose discovery runs.
    discovery: Option<String>,
    /// Counts discoveries, so a finished one finds nothing more.
    discoveries: u32,
}

/// An error reply: its name and message.
#[derive(Debug)]
struct Refusal(&'static str, &'static str);

impl Model {
    fn new(scenario: Scenario) -> Self {
        let devices = scenario
            .devices
            .into_iter()
            .map(|device| Device {
                address: device.address.to_uppercase(),
                name: device.name,
                alias: None,
                icon: device.icon,
                paired: device.paired,
                trusted: device.trusted.unwrap_or(device.paired),
                blocked: false,
                connected: device.connected && scenario.powered,
                known: device.known || device.paired || device.connected,
                in_range: device.in_range,
                battery: device.battery.map(|percent| percent.min(100)),
                pairing: device.pairing,
                pin: device.pin,
                rssi: device.rssi,
                discovered_after: device.discovered_after.max(0.0),
                busy: false,
                cancel: None,
            })
            .collect();
        Self {
            adapter: Adapter {
                address: scenario.address.to_uppercase(),
                alias: scenario.name.clone(),
                name: scenario.name,
                powered: scenario.powered,
                discoverable: scenario.discoverable,
                pairable: true,
            },
            devices,
            agent: None,
            discovery: None,
            discoveries: 0,
        }
    }

    fn reset(&mut self, scenario: Scenario) {
        let fresh = Self::new(scenario);
        self.adapter = fresh.adapter;
        self.devices = fresh.devices;
    }

    fn device(&self, path: &str) -> Option<&Device> {
        self.devices
            .iter()
            .find(|device| device.known && device.path() == path)
    }

    fn device_mut(&mut self, path: &str) -> Option<&mut Device> {
        self.devices
            .iter_mut()
            .find(|device| device.known && device.path() == path)
    }

    fn discovering(&self) -> bool {
        self.discovery.is_some()
    }

    fn set_powered(&mut self, powered: bool) {
        self.adapter.powered = powered;
        if !powered {
            self.stop_discovery();
            for device in &mut self.devices {
                device.connected = false;
            }
        }
    }

    fn stop_discovery(&mut self) {
        self.discovery = None;
        self.discoveries += 1;
    }

    /// Takes a device to connect or pair, refused as BlueZ would.
    fn take(&mut self, path: &str) -> Result<&mut Device, Refusal> {
        if !self.adapter.powered {
            return Err(Refusal(NOT_READY, "Resource Not Ready"));
        }
        let device = self
            .device_mut(path)
            .ok_or(Refusal(DOES_NOT_EXIST, "Does Not Exist"))?;
        if device.busy {
            return Err(Refusal(IN_PROGRESS, "In Progress"));
        }
        Ok(device)
    }

    fn done(&mut self, path: &str) {
        if let Some(device) = self.device_mut(path) {
            device.busy = false;
            device.cancel = None;
        }
    }

    /// A client left the bus: its discovery and its agent go with it.
    fn left(&mut self, owner: &str) {
        if self.discovery.as_deref() == Some(owner) {
            self.stop_discovery();
        }
        if self
            .agent
            .as_ref()
            .is_some_and(|agent| agent.owner == owner)
        {
            self.agent = None;
        }
    }
}

fn render(model: &Model) -> Tree {
    let mut tree = Tree::default();
    tree.add(BLUEZ_PATH, AGENT_MANAGER, Props::new());
    let adapter = &model.adapter;
    tree.add(
        ADAPTER_PATH,
        ADAPTER,
        props([
            ("Address", Variant::from(adapter.address.clone())),
            ("AddressType", Variant::from("public")),
            ("Name", Variant::from(adapter.name.clone())),
            ("Alias", Variant::from(adapter.alias.clone())),
            ("Class", Variant::from(0x007c_010c_u32)),
            ("Powered", Variant::from(adapter.powered)),
            (
                "PowerState",
                Variant::from(if adapter.powered { "on" } else { "off" }),
            ),
            ("Discoverable", Variant::from(adapter.discoverable)),
            ("DiscoverableTimeout", Variant::from(180_u32)),
            ("Pairable", Variant::from(adapter.pairable)),
            ("PairableTimeout", Variant::from(0_u32)),
            ("Discovering", Variant::from(model.discovering())),
            ("UUIDs", Variant::from(Vec::<String>::new())),
            ("Modalias", Variant::from("usb:v1D6Bp0246d0548")),
        ]),
    );
    for device in model.devices.iter().filter(|device| device.known) {
        let path = device.path();
        let alias = device
            .alias
            .clone()
            .or_else(|| device.name.clone())
            .unwrap_or_else(|| device.address.replace(':', "-"));
        let mut entries = props([
            ("Address", Variant::from(device.address.clone())),
            ("AddressType", Variant::from("public")),
            ("Alias", Variant::from(alias)),
            ("Paired", Variant::from(device.paired)),
            ("Bonded", Variant::from(device.paired)),
            ("Trusted", Variant::from(device.trusted)),
            ("Blocked", Variant::from(device.blocked)),
            (
                "LegacyPairing",
                Variant::from(device.pairing == Pairing::Pin),
            ),
            ("Connected", Variant::from(device.connected)),
            ("ServicesResolved", Variant::from(device.connected)),
            ("UUIDs", Variant::from(Vec::<String>::new())),
            ("Adapter", path_value(ADAPTER_PATH)),
        ]);
        if let Some(name) = &device.name {
            entries.insert("Name".to_owned(), Variant::from(name.clone()));
        }
        if let Some(icon) = &device.icon {
            entries.insert("Icon".to_owned(), Variant::from(icon.clone()));
        }
        if model.discovering() && device.in_range {
            entries.insert("RSSI".to_owned(), Variant::from(device.rssi));
        }
        tree.add(&path, DEVICE, entries);
        if let Some(battery) = device.battery.filter(|_| device.connected) {
            tree.add(
                &path,
                BATTERY,
                props([
                    ("Percentage", Variant::from(battery)),
                    ("Source", Variant::from("HFP 1.7")),
                ]),
            );
        }
    }
    tree
}

const METHODS: &[Method] = &[
    Method::new(AGENT_MANAGER, "RegisterAgent", &["o", "s"], &[]),
    Method::new(AGENT_MANAGER, "UnregisterAgent", &["o"], &[]),
    Method::new(AGENT_MANAGER, "RequestDefaultAgent", &["o"], &[]),
    Method::new(ADAPTER, "StartDiscovery", &[], &[]),
    Method::new(ADAPTER, "StopDiscovery", &[], &[]),
    Method::new(ADAPTER, "SetDiscoveryFilter", &["a{sv}"], &[]),
    Method::new(ADAPTER, "GetDiscoveryFilters", &[], &["as"]),
    Method::new(ADAPTER, "RemoveDevice", &["o"], &[]),
    Method::new(DEVICE, "Connect", &[], &[]),
    Method::new(DEVICE, "Disconnect", &[], &[]),
    Method::new(DEVICE, "Pair", &[], &[]),
    Method::new(DEVICE, "CancelPairing", &[], &[]),
];

/// Starts the fake on the bus at `address`.
pub(crate) async fn start(
    address: &str,
    scenario: Scenario,
    registry: &Registry,
) -> Result<(), Error> {
    let at_start = scenario.clone();
    let (connection, calls) = bus::connect(address).await?;
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .build()
        .map_err(|source| Error::Connect {
            address: address.to_owned(),
            source,
        })?;
    let departures = MessageStream::for_match_rule(rule, &connection, None)
        .await
        .map_err(|source| Error::Connect {
            address: address.to_owned(),
            source,
        })?;
    let served = Served::new(
        connection,
        Model::new(scenario),
        Spec {
            name: "BlueZ",
            render,
            methods: METHODS,
            object_manager: Some("/"),
            quiet: &[],
            unannounced: &[],
        },
    );
    bus::serve(Arc::clone(&served), calls, handle);
    tokio::spawn(follow_departures(Arc::clone(&served), departures));
    served.own(BLUEZ).await?;
    served.restore_with(move |model| model.reset(at_start.clone()));
    let part: Arc<dyn Part> = served;
    registry.register(Fake::new("bluetooth", vec![part]));
    Ok(())
}

async fn follow_departures(served: Arc<Served<Model>>, mut departures: MessageStream) {
    while let Some(message) = bus::next(&mut departures).await {
        let Ok(message) = message else { continue };
        let Ok((name, _old, new)) = message.body().deserialize::<(String, String, String)>() else {
            continue;
        };
        if new.is_empty() && name.starts_with(':') {
            served.change(|model| model.left(&name)).await;
        }
    }
}

async fn handle(served: Arc<Served<Model>>, call: Call) -> Reply {
    match (call.interface.as_str(), call.member.as_str()) {
        (AGENT_MANAGER, _) => agent_call(&served, &call).await,
        (ADAPTER, "StartDiscovery") => start_discovery(&served, &call).await,
        (ADAPTER, "StopDiscovery") => {
            let stopped = served
                .change(|model| {
                    let running = model.discovering();
                    model.stop_discovery();
                    running
                })
                .await;
            if stopped {
                call.done()
            } else {
                call.fail(FAILED, "No discovery started")
            }
        }
        (ADAPTER, "SetDiscoveryFilter") => call.done(),
        (ADAPTER, "GetDiscoveryFilters") => call.ok(&vec![
            "UUIDs",
            "RSSI",
            "Pathloss",
            "Transport",
            "DuplicateData",
            "Discoverable",
            "Pattern",
        ]),
        (ADAPTER, "RemoveDevice") => {
            let (path,) = match call.args::<(OwnedObjectPath,)>() {
                Ok(args) => args,
                Err(reply) => return reply,
            };
            let removed = served
                .change(|model| {
                    let device = model.device_mut(path.as_str())?;
                    device.known = false;
                    device.paired = false;
                    device.trusted = false;
                    device.connected = false;
                    device.alias = None;
                    Some(())
                })
                .await;
            match removed {
                Some(()) => call.done(),
                None => call.fail(DOES_NOT_EXIST, "Does Not Exist"),
            }
        }
        (DEVICE, "Connect") => connect(&served, &call).await,
        (DEVICE, "Disconnect") => disconnect(&served, &call).await,
        (DEVICE, "Pair") => pair(&served, &call).await,
        (DEVICE, "CancelPairing") => {
            let cancel = served
                .change(|model| model.device_mut(&call.path)?.cancel.take())
                .await;
            match cancel.map(|cancel| cancel.send(())) {
                Some(Ok(())) => call.done(),
                _ => call.fail(DOES_NOT_EXIST, "Does Not Exist"),
            }
        }
        (PROPERTIES, "Set") => set(&served, &call).await,
        _ => call.unknown(),
    }
}

async fn agent_call(served: &Served<Model>, call: &Call) -> Reply {
    match call.member.as_str() {
        "RegisterAgent" => {
            let (path, capability) = match call.args::<(OwnedObjectPath, String)>() {
                Ok(args) => args,
                Err(reply) => return reply,
            };
            let Some(owner) = call.sender() else {
                return call.fail(FAILED, "no sender");
            };
            debug!(%owner, path = path.as_str(), capability, "an agent registered");
            let agent = Agent {
                owner,
                path: path.as_str().to_owned(),
            };
            served.change(|model| model.agent = Some(agent)).await;
            call.done()
        }
        "UnregisterAgent" | "RequestDefaultAgent" => {
            let (path,) = match call.args::<(OwnedObjectPath,)>() {
                Ok(args) => args,
                Err(reply) => return reply,
            };
            let unregister = call.member == "UnregisterAgent";
            let found = served
                .change(|model| {
                    let found = model.agent.as_ref().is_some_and(|agent| {
                        Some(&agent.owner) == call.sender().as_ref() && agent.path == path.as_str()
                    });
                    if found && unregister {
                        model.agent = None;
                    }
                    found
                })
                .await;
            if found {
                call.done()
            } else {
                call.fail(DOES_NOT_EXIST, "Does Not Exist")
            }
        }
        _ => call.unknown(),
    }
}

async fn start_discovery(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let owner = call.sender().unwrap_or_default();
    let started = served
        .change(|model| {
            if !model.adapter.powered {
                return Err(Refusal(NOT_READY, "Resource Not Ready"));
            }
            if model.discovery.as_deref() == Some(owner.as_str()) {
                return Err(Refusal(IN_PROGRESS, "Operation already in progress"));
            }
            if model.discovering() {
                return Ok(None);
            }
            model.discovery = Some(owner.clone());
            model.discoveries += 1;
            let mut found: Vec<(f64, String)> = model
                .devices
                .iter()
                .filter(|device| !device.known && device.in_range)
                .map(|device| (device.discovered_after, device.path()))
                .collect();
            found.sort_by(|a, b| a.0.total_cmp(&b.0));
            Ok(Some((model.discoveries, found)))
        })
        .await;
    match started {
        Ok(Some((discovery, found))) => {
            tokio::spawn(discover(Arc::clone(served), discovery, found));
            call.done()
        }
        Ok(None) => call.done(),
        Err(Refusal(name, message)) => call.fail(name, message),
    }
}

/// Finds each device in range at its time into the discovery, while it runs.
async fn discover(served: Arc<Served<Model>>, discovery: u32, found: Vec<(f64, String)>) {
    let mut elapsed = 0.0;
    for (after, path) in found {
        let wait = (after - elapsed).max(0.0);
        elapsed = after;
        sleep(Duration::from_secs_f64(wait)).await;
        let running = served
            .change(|model| {
                if model.discoveries != discovery || !model.discovering() {
                    return false;
                }
                if let Some(device) = model
                    .devices
                    .iter_mut()
                    .find(|device| device.path() == path)
                {
                    device.known = true;
                }
                true
            })
            .await;
        if !running {
            return;
        }
    }
}

async fn connect(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let path = call.path.clone();
    let in_range = served
        .change(|model| {
            let device = model.take(&path)?;
            if device.connected {
                return Err(Refusal(ALREADY_CONNECTED, "Already Connected"));
            }
            if device.blocked {
                return Err(Refusal(FAILED, "Blocked"));
            }
            device.busy = true;
            Ok(device.in_range)
        })
        .await;
    let in_range = match in_range {
        Ok(in_range) => in_range,
        Err(Refusal(name, message)) => return call.fail(name, message),
    };
    if !in_range {
        sleep(PAGE_TIMEOUT).await;
        served.change(|model| model.done(&path)).await;
        return call.fail(FAILED, "br-connection-page-timeout");
    }
    sleep(CONNECTING).await;
    let connected = served
        .change(|model| {
            let powered = model.adapter.powered;
            model.done(&path);
            let device = model.device_mut(&path)?;
            device.connected = powered;
            Some(powered)
        })
        .await;
    match connected {
        Some(true) => call.done(),
        Some(false) => call.fail(FAILED, "br-connection-adapter-not-powered"),
        None => call.fail(DOES_NOT_EXIST, "Does Not Exist"),
    }
}

async fn disconnect(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let connected = served.read(|model| model.device(&call.path).map(|device| device.connected));
    match connected {
        None => return call.fail(DOES_NOT_EXIST, "Does Not Exist"),
        Some(false) => return call.fail(NOT_CONNECTED, "Not Connected"),
        Some(true) => {}
    }
    sleep(DISCONNECTING).await;
    served
        .change(|model| {
            if let Some(device) = model.device_mut(&call.path) {
                device.connected = false;
            }
        })
        .await;
    call.done()
}

/// What a pairing needs once it's under way.
struct Underway {
    pairing: Pairing,
    in_range: bool,
    agent: Option<Agent>,
    passkey: u32,
    pin: String,
}

async fn pair(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let path = call.path.clone();
    let started = served
        .change(|model| {
            let agent = model.agent.clone();
            let device = model.take(&path)?;
            if device.paired {
                return Err(Refusal(ALREADY_EXISTS, "Already Exists"));
            }
            let (cancel, cancelled) = oneshot::channel();
            device.busy = true;
            device.cancel = Some(cancel);
            let underway = Underway {
                pairing: device.pairing,
                in_range: device.in_range,
                agent,
                passkey: device.passkey(),
                pin: device.pin.clone(),
            };
            Ok((underway, cancelled))
        })
        .await;
    let (underway, cancelled) = match started {
        Ok(started) => started,
        Err(Refusal(name, message)) => return call.fail(name, message),
    };
    let outcome = tokio::select! {
        outcome = pairing(served, &path, &underway) => outcome,
        _ = cancelled => Err(Refusal(AUTHENTICATION_CANCELED, "Authentication Canceled")),
    };
    if let (Err(Refusal(AUTHENTICATION_CANCELED | AUTHENTICATION_TIMEOUT, _)), Some(agent)) =
        (&outcome, &underway.agent)
    {
        // the agent drops the question it shows
        if let Err(error) = ask(served, agent, "Cancel", &()).await {
            debug!(error = error.1, "the agent took no Cancel");
        }
    }
    let paired = outcome.is_ok();
    served
        .change(|model| {
            model.done(&path);
            if let Some(device) = model.device_mut(&path).filter(|_| paired) {
                device.paired = true;
            }
        })
        .await;
    match outcome {
        Ok(()) => call.done(),
        Err(Refusal(name, message)) => call.fail(name, message),
    }
}

/// The pairing itself: paging the device, then the question its way of pairing puts to the
/// agent.
async fn pairing(served: &Served<Model>, path: &str, underway: &Underway) -> Result<(), Refusal> {
    if !underway.in_range {
        sleep(PAGE_TIMEOUT).await;
        return Err(Refusal(CONNECTION_ATTEMPT_FAILED, "Page Timeout"));
    }
    if underway.pairing == Pairing::JustWorks {
        sleep(CONNECTING).await;
        return Ok(());
    }
    let Some(agent) = &underway.agent else {
        return Err(Refusal(AUTHENTICATION_FAILED, "Authentication Failed"));
    };
    let device = bus::object_path(path);
    let wrong = || Refusal(AUTHENTICATION_FAILED, "Authentication Failed");
    match underway.pairing {
        Pairing::JustWorks => Ok(()),
        Pairing::Confirm => {
            let body = (device, underway.passkey);
            answered(ask(served, agent, "RequestConfirmation", &body))
                .await
                .map(drop)
        }
        Pairing::DisplayPasskey => {
            // BlueZ shows it and carries on: the passkey is typed on the device
            let body = (device, underway.passkey, 0_u16);
            if let Err(error) = ask(served, agent, "DisplayPasskey", &body).await {
                debug!(error = error.1, "the agent showed no passkey");
            }
            sleep(TYPING).await;
            Ok(())
        }
        Pairing::EnterPasskey => {
            let reply = answered(ask(served, agent, "RequestPasskey", &(device,))).await?;
            let typed: u32 = reply.body().deserialize().map_err(|_mistyped| wrong())?;
            if underway.pin.parse() == Ok(typed) {
                Ok(())
            } else {
                Err(wrong())
            }
        }
        Pairing::Pin => {
            let reply = answered(ask(served, agent, "RequestPinCode", &(device,))).await?;
            let typed: String = reply.body().deserialize().map_err(|_mistyped| wrong())?;
            if typed == underway.pin {
                Ok(())
            } else {
                Err(wrong())
            }
        }
    }
}

/// Calls the agent; its refusal becomes BlueZ's for the pairing.
async fn ask<B>(
    served: &Served<Model>,
    agent: &Agent,
    method: &str,
    body: &B,
) -> Result<Message, Refusal>
where
    B: Serialize + DynamicType,
{
    served
        .connection()
        .call_method(
            Some(agent.owner.as_str()),
            agent.path.as_str(),
            Some(AGENT),
            method,
            body,
        )
        .await
        .map_err(|error| match error {
            zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.Rejected" => {
                Refusal(AUTHENTICATION_REJECTED, "Authentication Rejected")
            }
            zbus::Error::MethodError(name, _, _) if name.as_str() == "org.bluez.Error.Canceled" => {
                Refusal(AUTHENTICATION_CANCELED, "Authentication Canceled")
            }
            _ => Refusal(AUTHENTICATION_FAILED, "Authentication Failed"),
        })
}

/// The agent's answer, or a timeout after as long as BlueZ waits.
async fn answered(
    asked: impl Future<Output = Result<Message, Refusal>>,
) -> Result<Message, Refusal> {
    timeout(AGENT_TIMEOUT, asked).await.unwrap_or(Err(Refusal(
        AUTHENTICATION_TIMEOUT,
        "Authentication Timeout",
    )))
}

async fn set(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let (interface, name, value) = match call.args::<(String, String, OwnedVariant)>() {
        Ok(args) => args,
        Err(reply) => return reply,
    };
    let flag = bool::try_from(&value).ok();
    let text = String::try_from(value).ok();
    let path = call.path.clone();
    let set = served
        .change(
            |model| match (interface.as_str(), name.as_str(), flag, text) {
                (ADAPTER, "Powered", Some(powered), _) => {
                    model.set_powered(powered);
                    true
                }
                (ADAPTER, "Discoverable", Some(discoverable), _) => {
                    model.adapter.discoverable = discoverable;
                    true
                }
                (ADAPTER, "Pairable", Some(pairable), _) => {
                    model.adapter.pairable = pairable;
                    true
                }
                (ADAPTER, "Alias", _, Some(alias)) => {
                    model.adapter.alias = alias;
                    true
                }
                (DEVICE, property, flag, text) => {
                    let Some(device) = model.device_mut(&path) else {
                        return false;
                    };
                    match (property, flag, text) {
                        ("Trusted", Some(trusted), _) => device.trusted = trusted,
                        ("Blocked", Some(blocked), _) => {
                            device.blocked = blocked;
                            device.connected &= !blocked;
                        }
                        ("Alias", _, Some(alias)) => device.alias = Some(alias),
                        _ => return false,
                    }
                    true
                }
                _ => false,
            },
        )
        .await;
    if set {
        call.done()
    } else {
        call.fail(INVALID_ARGS, format!("{name} can't be set to that"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario() -> Scenario {
        toml::from_str(
            r#"
            [[device]]
            address = "aa:00:00:00:00:01"
            name = "Headset"
            icon = "audio-headset"
            paired = true
            connected = true
            battery = 70
            [[device]]
            address = "AA:00:00:00:00:02"
            name = "Speaker"
            discovered-after = 2.0
            [[device]]
            address = "AA:00:00:00:00:03"
            name = "Far"
            known = true
            in-range = false
            "#,
        )
        .unwrap()
    }

    fn laptop() -> Model {
        Model::new(scenario())
    }

    #[test]
    fn a_reset_puts_the_devices_and_the_adapter_back_to_the_scenarios() {
        let mut model = laptop();
        let speaker = "/org/bluez/hci0/dev_AA_00_00_00_00_02";
        model.devices[1].known = true;
        model.devices[1].paired = true;
        model.devices[0].paired = false;
        model.set_powered(false);
        assert!(model.device(speaker).is_some());

        model.reset(scenario());
        assert!(model.device(speaker).is_none());
        assert!(model.devices[0].paired);
        assert!(model.adapter.powered);
    }

    #[test]
    fn known_devices_are_objects_and_a_battery_shows_while_connected() {
        let model = laptop();
        let tree = format!("{:?}", render(&model));
        assert!(tree.contains("dev_AA_00_00_00_00_01"));
        assert!(!tree.contains("dev_AA_00_00_00_00_02"));
        assert!(tree.contains("dev_AA_00_00_00_00_03"));
        assert!(tree.contains(BATTERY));
    }

    #[test]
    fn powering_off_disconnects_and_ends_discovery() {
        let mut model = laptop();
        model.discovery = Some(":1.5".into());
        model.set_powered(false);
        assert!(!model.discovering());
        assert!(model.devices.iter().all(|device| !device.connected));
        let tree = format!("{:?}", render(&model));
        assert!(!tree.contains(BATTERY));
        assert_eq!(
            model
                .take("/org/bluez/hci0/dev_AA_00_00_00_00_01")
                .unwrap_err()
                .0,
            NOT_READY
        );
    }

    #[test]
    fn a_client_leaving_takes_its_discovery_and_agent() {
        let mut model = laptop();
        model.discovery = Some(":1.5".into());
        model.agent = Some(Agent {
            owner: ":1.5".into(),
            path: "/agent".into(),
        });
        model.left(":1.6");
        assert!(model.discovering());
        model.left(":1.5");
        assert!(!model.discovering());
        assert!(model.agent.is_none());
    }

    #[test]
    fn passkeys_have_six_digits() {
        let model = laptop();
        for device in &model.devices {
            assert!(device.passkey() < 1_000_000);
        }
    }
}
