//! A fake NetworkManager on the system bus: devices (loopback, wired, Wi-Fi, and `WireGuard`,
//! which exists while its connection is up), their IP configurations, access points, saved
//! connections, and active ones, a VPN among them. Activating steps through NetworkManager's
//! device states, a wrong or missing Wi-Fi password fails as NetworkManager's activation does,
//! switching Wi-Fi off takes its connections down and on again connects what connects
//! automatically, and a scan finds the access points the scenario keeps for it. A connection that
//! lacks its secret (no saved password, a wrong one, an 802.1X network) asks the registered secret
//! agent for it, as NetworkManager does: `GetSecrets` with `REQUEST_NEW` after a wrong one,
//! `CancelGetSecrets` when the activation is taken down or the agent takes too long; no agent, or
//! one that gives none, fails the device with `NoSecrets`. A `WireGuard` connection with a
//! `private-key` (and a `peer` with its `preshared-key`) in the scenario leaves them to the agent
//! the same way, and reads the reply as NetworkManager does.

use std::collections::HashMap;
use std::net::IpAddr;

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep};
use tracing::{debug, warn};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use crate::Error;
use crate::bus::{
    self, Call, INVALID_ARGS, Method, PROPERTIES, Props, Reply, Served, Spec, Tree, path_value,
    paths_value, props,
};
use crate::control::{Boxed, Fake, Part, Registry};
use crate::faults::{Action, Fault, Tape, Times};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRED: &str = "org.freedesktop.NetworkManager.Device.Wired";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const WIREGUARD: &str = "org.freedesktop.NetworkManager.Device.WireGuard";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const VPN: &str = "org.freedesktop.NetworkManager.VPN.Connection";
const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";
const IP6: &str = "org.freedesktop.NetworkManager.IP6Config";
const AGENT_MANAGER: &str = "org.freedesktop.NetworkManager.AgentManager";
const AGENT_MANAGER_PATH: &str = "/org/freedesktop/NetworkManager/AgentManager";
const AGENT: &str = "org.freedesktop.NetworkManager.SecretAgent";
const AGENT_PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";

const UNKNOWN_CONNECTION: &str = "org.freedesktop.NetworkManager.UnknownConnection";
const UNKNOWN_DEVICE: &str = "org.freedesktop.NetworkManager.UnknownDevice";
const NOT_AVAILABLE: &str = "org.freedesktop.NetworkManager.ConnectionNotAvailable";
const NOT_ACTIVE: &str = "org.freedesktop.NetworkManager.ConnectionNotActive";
const DEVICE_NOT_ACTIVE: &str = "org.freedesktop.NetworkManager.Device.NotActive";
const NOT_ALLOWED: &str = "org.freedesktop.NetworkManager.Device.NotAllowed";
const READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";
const NOT_REGISTERED: &str = "org.freedesktop.NetworkManager.AgentManager.NotRegistered";

/// How long each step of activating or deactivating takes.
const STEP: Duration = Duration::from_millis(400);
/// How long a Wi-Fi scan takes.
const SCAN: Duration = Duration::from_millis(1500);
/// How long the secret agent gets to answer, as NetworkManager's own activation limit is two
/// minutes; `secrets-timeout-ms` of the scenario changes it.
const SECRETS_TIMEOUT: Duration = Duration::from_secs(120);
/// How often an activation waiting for the agent looks whether it was taken down meanwhile.
const WATCH: Duration = Duration::from_millis(50);
// NMSecretAgentGetSecretsFlags
const ALLOW_INTERACTION: u32 = 0x1;
const REQUEST_NEW: u32 = 0x2;

// NMDeviceState
const UNMANAGED: u32 = 10;
const UNAVAILABLE: u32 = 20;
const DISCONNECTED: u32 = 30;
const PREPARE: u32 = 40;
const CONFIG: u32 = 50;
const NEED_AUTH: u32 = 60;
const IP_CONFIG: u32 = 70;
const ACTIVATED: u32 = 100;
const DEACTIVATING: u32 = 110;
const FAILED: u32 = 120;
// NMDeviceStateReason
const NO_SECRETS: u32 = 7;

// NMActiveConnectionState
const ACTIVE_ACTIVATING: u32 = 1;
const ACTIVE_ACTIVATED: u32 = 2;
const ACTIVE_DEACTIVATING: u32 = 3;
const ACTIVE_DEACTIVATED: u32 = 4;

/// The `[network]` section.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    /// What the connectivity check finds while something is connected.
    #[serde(default)]
    connectivity: Connectivity,
    #[serde(default = "bus::yes")]
    wireless_enabled: bool,
    /// The radio switch; off, Wi-Fi can't be switched on.
    #[serde(default = "bus::yes")]
    wireless_hardware_enabled: bool,
    #[serde(default, rename = "device")]
    devices: Vec<DeviceScenario>,
    #[serde(default, rename = "access-point")]
    access_points: Vec<AccessPointScenario>,
    #[serde(default, rename = "connection")]
    connections: Vec<ConnectionScenario>,
    /// How long, in milliseconds, the secret agent gets to answer `GetSecrets` before the
    /// activation is cancelled; two minutes without.
    secrets_timeout_ms: Option<u64>,
    /// What NetworkManager says of the connection's cost.
    #[serde(default)]
    metered: Metered,
}

/// NetworkManager's `NMMetered`.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Metered {
    Unknown,
    Yes,
    No,
    GuessYes,
    #[default]
    GuessNo,
}

impl Metered {
    fn nm(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::Yes => 1,
            Self::No => 2,
            Self::GuessYes => 3,
            Self::GuessNo => 4,
        }
    }
}

/// What the connectivity check finds.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Connectivity {
    #[default]
    Full,
    Limited,
    Portal,
    None,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct DeviceScenario {
    interface: String,
    kind: DeviceKind,
    /// Wired: whether a cable is plugged in.
    #[serde(default = "bus::yes")]
    cable: bool,
    /// The addresses it gets while connected, as `address/prefix`.
    #[serde(default)]
    ipv4: Vec<String>,
    #[serde(default)]
    ipv6: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum DeviceKind {
    Loopback,
    Ethernet,
    Wifi,
    #[serde(skip)]
    WireGuard,
}

impl DeviceKind {
    /// `NMDeviceType`.
    fn nm(self) -> u32 {
        match self {
            Self::Ethernet => 1,
            Self::Wifi => 2,
            Self::WireGuard => 29,
            Self::Loopback => 32,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct AccessPointScenario {
    ssid: String,
    /// The Wi-Fi device that sees it.
    device: String,
    strength: u8,
    #[serde(default = "channel_1")]
    frequency: u32,
    #[serde(default)]
    security: Security,
    /// What joining takes; without, any password does.
    password: Option<String>,
    /// Shown only once a scan found it.
    #[serde(default)]
    after_scan: bool,
}

fn channel_1() -> u32 {
    2412
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Security {
    #[default]
    Open,
    Owe,
    Wep,
    Wpa2,
    Wpa3,
    Wpa2Wpa3,
    Enterprise,
}

impl Security {
    /// `Flags`, `WpaFlags`, and `RsnFlags` of an access point.
    fn flags(self) -> (u32, u32, u32) {
        const PRIVACY: u32 = 0x1;
        const CCMP: u32 = 0x8 | 0x80;
        const PSK: u32 = 0x100;
        const EAP: u32 = 0x200;
        const SAE: u32 = 0x400;
        const OWE: u32 = 0x800;
        match self {
            Self::Open => (0, 0, 0),
            Self::Owe => (PRIVACY, 0, OWE | CCMP),
            Self::Wep => (PRIVACY, 0, 0),
            Self::Wpa2 => (PRIVACY, 0, PSK | CCMP),
            Self::Wpa3 => (PRIVACY, 0, SAE | CCMP),
            Self::Wpa2Wpa3 => (PRIVACY, 0, PSK | SAE | CCMP),
            Self::Enterprise => (PRIVACY, 0, EAP | CCMP),
        }
    }

    fn needs_secret(self) -> bool {
        !matches!(self, Self::Open | Self::Owe)
    }

    /// `key-mgmt` of a connection to it.
    fn key_management(self) -> Option<&'static str> {
        match self {
            Self::Open => None,
            Self::Owe => Some("owe"),
            Self::Wep => Some("none"),
            Self::Wpa2 | Self::Wpa2Wpa3 => Some("wpa-psk"),
            Self::Wpa3 => Some("sae"),
            Self::Enterprise => Some("wpa-eap"),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct ConnectionScenario {
    id: String,
    kind: ConnectionKind,
    uuid: Option<String>,
    /// Wi-Fi: the network's name, the id without.
    ssid: Option<String>,
    /// Wi-Fi: the saved password.
    password: Option<String>,
    #[serde(default = "bus::yes")]
    autoconnect: bool,
    /// Up from the start.
    #[serde(default)]
    active: bool,
    /// Wi-Fi, up from the start: the frequency of the access point it is on; the strongest one of
    /// its network without.
    frequency: Option<u32>,
    /// `WireGuard`: the interface it creates, `wg0` without.
    interface: Option<String>,
    /// `WireGuard`: its addresses.
    #[serde(default)]
    ipv4: Vec<String>,
    #[serde(default)]
    ipv6: Vec<String>,
    /// `WireGuard`: the private key the agent must give; set, the profile leaves it to an agent.
    private_key: Option<String>,
    /// `WireGuard`: the public key of a peer whose pre-shared key the agent must give too, with
    /// `preshared-key`.
    peer: Option<String>,
    preshared_key: Option<String>,
}

/// The secrets a `WireGuard` profile leaves to an agent.
#[derive(Debug, Clone)]
struct WireGuardKeys {
    private_key: String,
    /// A peer's public key and the pre-shared key the agent must give for it.
    peer: Option<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ConnectionKind {
    Ethernet,
    Wifi,
    Vpn,
    #[serde(rename = "wireguard")]
    WireGuard,
    #[serde(skip)]
    Loopback,
}

impl ConnectionKind {
    fn nm(self) -> &'static str {
        match self {
            Self::Ethernet => "802-3-ethernet",
            Self::Wifi => "802-11-wireless",
            Self::Vpn => "vpn",
            Self::WireGuard => "wireguard",
            Self::Loopback => "loopback",
        }
    }

    /// Whether it has a device of its own, rather than riding on another connection's.
    fn has_device(self) -> bool {
        self != Self::Vpn
    }
}

type Address = (String, u32);

fn addresses(list: &[String]) -> Result<Vec<Address>, Error> {
    list.iter()
        .map(|text| {
            let parsed = text.split_once('/').and_then(|(address, prefix)| {
                let ip: IpAddr = address.parse().ok()?;
                let prefix: u32 = prefix.parse().ok()?;
                let longest = if ip.is_ipv4() { 32 } else { 128 };
                (prefix <= longest).then(|| (address.to_owned(), prefix))
            });
            parsed.ok_or_else(|| Error::Scenario {
                problem: format!("has {text:?}, which isn't an address/prefix"),
            })
        })
        .collect()
}

#[derive(Debug)]
struct Device {
    number: u32,
    interface: String,
    kind: DeviceKind,
    state: u32,
    cable: bool,
    ipv4: Vec<Address>,
    ipv6: Vec<Address>,
    /// The connection active on it, a VPN's not counted.
    active: Option<u32>,
    /// When it last scanned, in milliseconds since the fake started.
    last_scan: Option<u64>,
}

#[derive(Debug)]
struct AccessPoint {
    number: u32,
    device: String,
    ssid: String,
    strength: u8,
    frequency: u32,
    security: Security,
    password: Option<String>,
    visible: bool,
}

#[derive(Debug)]
struct Saved {
    number: u32,
    id: String,
    uuid: String,
    kind: ConnectionKind,
    autoconnect: bool,
    ssid: Option<String>,
    password: Option<String>,
    interface: Option<String>,
    /// `WireGuard`: what the agent must give; none, the profile holds its keys.
    keys: Option<WireGuardKeys>,
    ipv4: Vec<Address>,
    ipv6: Vec<Address>,
    /// Only in memory, until `Save`.
    unsaved: bool,
    /// The frequency of the access point it comes up on at the start.
    frequency: Option<u32>,
}

#[derive(Debug)]
struct Active {
    number: u32,
    /// The saved connection's number.
    connection: u32,
    device: String,
    state: u32,
    access_point: Option<u32>,
    /// Activation will fail for want of the right password.
    fails: bool,
    /// Whether the secret agent gave something, which the connection doesn't keep: agent-owned
    /// secrets are asked every time.
    given: bool,
}

#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the fake's switches, one per property and behaviour"
)]
pub(crate) struct Model {
    connectivity: Connectivity,
    /// NetworkManager's `Enable`: off, it is asleep and manages no device.
    networking_enabled: bool,
    wireless_enabled: bool,
    wireless_hardware_enabled: bool,
    metered: Metered,
    devices: Vec<Device>,
    access_points: Vec<AccessPoint>,
    connections: Vec<Saved>,
    active: Vec<Active>,
    /// The next object's number; one sequence for all kinds keeps every path unique.
    next: u32,
    scans: usize,
    started: Instant,
    /// The unique name of the registered secret agent.
    agent: Option<String>,
    secrets_timeout: Duration,
    /// What the scenario had up and whether it had Wi-Fi on, for [`Self::reset`].
    start_up: Vec<u32>,
    start_wireless: bool,
    /// Where a library user hears of the calls; the session's fake has none.
    calls: Option<mpsc::UnboundedSender<ClientCall>>,
    hangs_on_activate: bool,
    /// The `NMDeviceStateReason` a failed device carries.
    fail_reason: u32,
    hangs_on_scan: bool,
    hangs_on_saved: bool,
    slow_wireless_enabled: Duration,
    scan_time: Duration,
}

/// A call a client made, as the fake received it, for the tests that serve it on a bus of their
/// own. A call is recorded before the fake checks it or acts on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientCall {
    SetWirelessEnabled(bool),
    SetNetworkingEnabled(bool),
    Activate {
        connection: String,
        device: String,
        specific_object: String,
    },
    AddAndActivate {
        ssid: Vec<u8>,
        key_management: Option<String>,
        psk: Option<String>,
        persist: Option<String>,
        device: String,
        specific_object: String,
    },
    Deactivate(String),
    Disconnect(String),
    Save(String),
    /// `Update2` on the connection at the path: its flags, the `setting.key` entries whose value
    /// differs from the profile's or is new, and those the profile has that the update leaves
    /// out.
    Update2 {
        path: String,
        flags: u32,
        changed: Vec<String>,
        dropped: Vec<String>,
    },
    Delete(String),
    RequestScan(String),
    RegisterAgent {
        identifier: String,
        capabilities: u32,
    },
    UnregisterAgent,
}

/// A signal of NetworkManager's own, beyond the property changes.
#[derive(Debug)]
enum Signal {
    DeviceAdded(String),
    DeviceRemoved(String),
    AccessPointAdded {
        device: String,
        access_point: String,
    },
    NewConnection(String),
    ConnectionRemoved(String),
}

/// What NetworkManager's `GetSecrets` carries.
#[derive(Debug)]
struct Ask {
    settings: HashMap<&'static str, HashMap<&'static str, Variant<'static>>>,
    path: String,
    setting: &'static str,
    hints: Vec<String>,
    flags: u32,
}

/// What the agent gave for a setting.
#[derive(Debug)]
enum Given {
    /// A Wi-Fi password: the value of the hint.
    Password(String),
    /// A `WireGuard` setting's dictionary, as it came.
    WireGuard(HashMap<String, OwnedVariant>),
}

impl From<&str> for Given {
    fn from(password: &str) -> Self {
        Self::Password(password.to_owned())
    }
}

impl From<String> for Given {
    fn from(password: String) -> Self {
        Self::Password(password)
    }
}

/// An error reply: its name and message.
#[derive(Debug)]
struct Refusal(&'static str, String);

/// Where a connection goes up.
#[derive(Debug)]
struct Route {
    kind: ConnectionKind,
    device: String,
    access_point_number: Option<u32>,
    fails: bool,
}

fn device_path(number: u32) -> String {
    format!("{NM_PATH}/Devices/{number}")
}

fn access_point_path(number: u32) -> String {
    format!("{NM_PATH}/AccessPoint/{number}")
}

fn saved_path(number: u32) -> String {
    format!("{SETTINGS_PATH}/{number}")
}

fn active_path(number: u32) -> String {
    format!("{NM_PATH}/ActiveConnection/{number}")
}

fn ip4_path(number: u32) -> String {
    format!("{NM_PATH}/IP4Config/{number}")
}

fn ip6_path(number: u32) -> String {
    format!("{NM_PATH}/IP6Config/{number}")
}

/// The number at the end of `path` under `prefix`.
fn number(path: &str, prefix: &str) -> Option<u32> {
    path.strip_prefix(prefix)?.strip_prefix('/')?.parse().ok()
}

/// A made-up hardware address, the same for the same number.
fn mac(number: u32) -> String {
    let [a, b, c, d] = number.to_be_bytes();
    format!("02:00:{a:02X}:{b:02X}:{c:02X}:{d:02X}")
}

/// A made-up UUID, the same for the same number.
fn uuid(number: u32) -> String {
    format!("f4ce0000-0000-4000-8000-{number:012x}")
}

impl Model {
    fn new(scenario: Scenario) -> Result<Self, Error> {
        let mut model = Self {
            connectivity: scenario.connectivity,
            networking_enabled: true,
            wireless_enabled: scenario.wireless_enabled && scenario.wireless_hardware_enabled,
            wireless_hardware_enabled: scenario.wireless_hardware_enabled,
            metered: scenario.metered,
            devices: Vec::new(),
            access_points: Vec::new(),
            connections: Vec::new(),
            active: Vec::new(),
            next: 1,
            scans: 0,
            started: Instant::now(),
            agent: None,
            secrets_timeout: scenario
                .secrets_timeout_ms
                .map_or(SECRETS_TIMEOUT, Duration::from_millis),
            start_up: Vec::new(),
            start_wireless: scenario.wireless_enabled,
            calls: None,
            hangs_on_activate: false,
            fail_reason: NO_SECRETS,
            hangs_on_scan: false,
            hangs_on_saved: false,
            slow_wireless_enabled: Duration::ZERO,
            scan_time: SCAN,
        };
        model.load_devices(scenario.devices, scenario.access_points)?;
        let up = model.load_connections(scenario.connections)?;
        model.start_up.clone_from(&up);
        model.bring_up(up)?;
        Ok(model)
    }

    fn load_devices(
        &mut self,
        devices: Vec<DeviceScenario>,
        access_points: Vec<AccessPointScenario>,
    ) -> Result<(), Error> {
        for device in devices {
            let number = self.number();
            self.devices.push(Device {
                number,
                interface: device.interface,
                kind: device.kind,
                state: DISCONNECTED,
                cable: device.cable,
                ipv4: addresses(&device.ipv4)?,
                ipv6: addresses(&device.ipv6)?,
                active: None,
                last_scan: None,
            });
        }
        for device in &mut self.devices {
            device.state = base_state(device, self.wireless_enabled, true);
        }
        for access_point in access_points {
            let wifi = self.device(&access_point.device).map(|device| device.kind);
            if wifi != Some(DeviceKind::Wifi) {
                return Err(Error::Scenario {
                    problem: format!(
                        "has the access point {:?} on {:?}, which is no Wi-Fi device",
                        access_point.ssid, access_point.device
                    ),
                });
            }
            let number = self.number();
            self.access_points.push(AccessPoint {
                number,
                device: access_point.device,
                ssid: access_point.ssid,
                strength: access_point.strength.min(100),
                frequency: access_point.frequency,
                security: access_point.security,
                password: access_point.password,
                visible: !access_point.after_scan,
            });
        }
        Ok(())
    }

    /// Saves the connections, and a loopback one per loopback device; returns those to be up.
    fn load_connections(
        &mut self,
        connections: Vec<ConnectionScenario>,
    ) -> Result<Vec<u32>, Error> {
        let loopbacks: Vec<String> = self
            .devices
            .iter()
            .filter(|device| device.kind == DeviceKind::Loopback)
            .map(|device| device.interface.clone())
            .collect();
        let mut up = Vec::new();
        for interface in loopbacks {
            let number = self.number();
            self.connections.push(Saved {
                number,
                id: interface.clone(),
                uuid: uuid(number),
                kind: ConnectionKind::Loopback,
                autoconnect: true,
                ssid: None,
                password: None,
                interface: Some(interface),
                keys: None,
                ipv4: Vec::new(),
                ipv6: Vec::new(),
                unsaved: false,
                frequency: None,
            });
            up.push(number);
        }
        for connection in connections {
            let active = connection.active;
            let number = self.save_connection(connection)?;
            if active {
                up.push(number);
            }
        }
        Ok(up)
    }

    /// Saves a connection of the scenario's kind; returns its number.
    fn save_connection(&mut self, connection: ConnectionScenario) -> Result<u32, Error> {
        let number = self.number();
        let ssid = (connection.kind == ConnectionKind::Wifi)
            .then(|| connection.ssid.unwrap_or_else(|| connection.id.clone()));
        let interface = (connection.kind == ConnectionKind::WireGuard)
            .then(|| connection.interface.unwrap_or_else(|| "wg0".to_owned()));
        let keys = wireguard_keys(
            &connection.id,
            connection.private_key,
            connection.peer,
            connection.preshared_key,
        )?;
        self.connections.push(Saved {
            number,
            uuid: connection.uuid.unwrap_or_else(|| uuid(number)),
            id: connection.id,
            kind: connection.kind,
            autoconnect: connection.autoconnect,
            ssid,
            password: connection.password,
            interface,
            keys,
            ipv4: addresses(&connection.ipv4)?,
            ipv6: addresses(&connection.ipv6)?,
            unsaved: false,
            frequency: connection.frequency,
        });
        Ok(number)
    }

    /// Activates the connections up from the start, at once.
    fn bring_up(&mut self, mut up: Vec<u32>) -> Result<(), Error> {
        // VPNs last: they need the connection they ride on
        up.sort_by_key(|number| {
            self.connection(*number)
                .is_some_and(|saved| saved.kind == ConnectionKind::Vpn)
        });
        for number in up {
            let id = self
                .connection(number)
                .map(|saved| saved.id.clone())
                .unwrap_or_default();
            let access_point = self.access_point_on_start(number);
            let (active, _signals) =
                self.begin(number, None, access_point)
                    .map_err(|refusal| Error::Scenario {
                        problem: format!("can't have {id:?} up: {}", refusal.1),
                    })?;
            if !self.finish(active) {
                return Err(Error::Scenario {
                    problem: format!("has {id:?} up without the network's password"),
                });
            }
        }
        Ok(())
    }

    /// The access point a Wi-Fi connection that starts up is on, when the scenario names its
    /// frequency.
    fn access_point_on_start(&self, connection: u32) -> Option<u32> {
        let saved = self.connection(connection)?;
        let frequency = saved.frequency?;
        self.access_points
            .iter()
            .find(|access_point| {
                Some(&access_point.ssid) == saved.ssid.as_ref()
                    && access_point.frequency == frequency
            })
            .map(|access_point| access_point.number)
    }

    /// Puts the activations and the Wi-Fi switch back to the scenario's: what a test joined or
    /// switched goes down, what the scenario had up comes up again. Saved connections stay.
    fn reset(&mut self) -> Result<Vec<Signal>, Refusal> {
        let mut signals = self.set_networking(true);
        signals.extend(self.set_wireless(self.start_wireless));
        let active: Vec<u32> = self.active.iter().map(|active| active.number).collect();
        for number in active {
            signals.extend(self.drop_active(number));
        }
        let mut up = self.start_up.clone();
        up.sort_by_key(|number| {
            self.connection(*number)
                .is_some_and(|saved| saved.kind == ConnectionKind::Vpn)
        });
        for number in up {
            let access_point = self.access_point_on_start(number);
            let (active, more) = self.begin(number, None, access_point)?;
            signals.extend(more);
            self.finish(active);
        }
        Ok(signals)
    }

    fn record(&self, call: ClientCall) {
        if let Some(calls) = &self.calls {
            // a test that stopped listening has no use for the calls
            calls.send(call).unwrap_or_default();
        }
    }

    fn number(&mut self) -> u32 {
        let number = self.next;
        self.next += 1;
        number
    }

    fn device(&self, interface: &str) -> Option<&Device> {
        self.devices
            .iter()
            .find(|device| device.interface == interface)
    }

    fn device_mut(&mut self, interface: &str) -> Option<&mut Device> {
        self.devices
            .iter_mut()
            .find(|device| device.interface == interface)
    }

    fn device_by_path(&self, path: &str) -> Option<&Device> {
        let number = number(path, &format!("{NM_PATH}/Devices"))?;
        self.devices.iter().find(|device| device.number == number)
    }

    fn connection(&self, number: u32) -> Option<&Saved> {
        self.connections.iter().find(|saved| saved.number == number)
    }

    fn connection_mut(&mut self, number: u32) -> Option<&mut Saved> {
        self.connections
            .iter_mut()
            .find(|saved| saved.number == number)
    }

    fn active(&self, number: u32) -> Option<&Active> {
        self.active.iter().find(|active| active.number == number)
    }

    fn active_mut(&mut self, number: u32) -> Option<&mut Active> {
        self.active
            .iter_mut()
            .find(|active| active.number == number)
    }

    fn kind_of(&self, active: &Active) -> Option<ConnectionKind> {
        self.connection(active.connection).map(|saved| saved.kind)
    }

    /// The activated connection that holds the default route: wired before Wi-Fi, as
    /// NetworkManager's route metrics have it.
    fn primary(&self) -> Option<&Active> {
        [ConnectionKind::Ethernet, ConnectionKind::Wifi]
            .into_iter()
            .find_map(|kind| {
                self.active.iter().find(|active| {
                    active.state == ACTIVE_ACTIVATED && self.kind_of(active) == Some(kind)
                })
            })
    }

    /// `NMState`.
    fn state(&self) -> u32 {
        if !self.networking_enabled {
            return 10;
        }
        let up = |state| {
            self.active.iter().any(|active| {
                active.state == state
                    && !matches!(
                        self.kind_of(active),
                        Some(ConnectionKind::Loopback | ConnectionKind::Vpn)
                    )
            })
        };
        if self.primary().is_some() {
            match self.connectivity {
                Connectivity::Full => 70,
                Connectivity::Limited | Connectivity::Portal => 60,
                Connectivity::None => 50,
            }
        } else if up(ACTIVE_ACTIVATED) {
            50
        } else if up(ACTIVE_ACTIVATING) {
            40
        } else {
            20
        }
    }

    /// `NMConnectivityState`.
    fn connectivity(&self) -> u32 {
        match (self.primary(), self.connectivity) {
            (None, _) | (Some(_), Connectivity::None) => 1,
            (Some(_), Connectivity::Portal) => 2,
            (Some(_), Connectivity::Limited) => 3,
            (Some(_), Connectivity::Full) => 4,
        }
    }

    fn visible_access_points<'a>(
        &'a self,
        device: &'a str,
    ) -> impl Iterator<Item = &'a AccessPoint> {
        self.access_points.iter().filter(move |access_point| {
            self.wireless_enabled && access_point.visible && access_point.device == device
        })
    }

    /// Where the saved connection `connection` would go up: on `device`, through
    /// `access_point` for Wi-Fi; `None` picks them as NetworkManager does.
    fn route(
        &self,
        connection: u32,
        device: Option<String>,
        access_point: Option<u32>,
    ) -> Result<Route, Refusal> {
        let saved = self
            .connection(connection)
            .ok_or_else(|| Refusal(UNKNOWN_CONNECTION, format!("no connection {connection}")))?;
        let unavailable = |why: &str| Refusal(NOT_AVAILABLE, format!("{}: {why}", saved.id));
        let first = |kind| {
            self.devices
                .iter()
                .find(|device| device.kind == kind)
                .map(|device| device.interface.clone())
        };
        let mut route = Route {
            kind: saved.kind,
            device: String::new(),
            access_point_number: None,
            fails: false,
        };
        route.device = match saved.kind {
            ConnectionKind::Wifi => {
                let device = device
                    .or_else(|| first(DeviceKind::Wifi))
                    .ok_or_else(|| unavailable("no Wi-Fi device"))?;
                if !self.wireless_enabled {
                    return Err(unavailable("Wi-Fi is off"));
                }
                let chosen = self
                    .visible_access_points(&device)
                    .filter(|candidate| {
                        Some(&candidate.ssid) == saved.ssid.as_ref()
                            && access_point.is_none_or(|number| candidate.number == number)
                    })
                    .max_by_key(|candidate| candidate.strength)
                    .ok_or_else(|| unavailable("the network isn't in range"))?;
                route.fails = chosen.security.needs_secret()
                    && match (&chosen.password, &saved.password) {
                        (_, None) => true,
                        (Some(right), Some(given)) => right != given,
                        (None, Some(_)) => false,
                    };
                route.access_point_number = Some(chosen.number);
                device
            }
            ConnectionKind::Ethernet => {
                let device = device
                    .or_else(|| first(DeviceKind::Ethernet))
                    .ok_or_else(|| unavailable("no wired device"))?;
                if !self.device(&device).is_some_and(|device| device.cable) {
                    return Err(unavailable("no cable is plugged in"));
                }
                device
            }
            ConnectionKind::Vpn => self
                .primary()
                .map(|primary| primary.device.clone())
                .ok_or_else(|| unavailable("a VPN needs a connection to ride on"))?,
            ConnectionKind::WireGuard | ConnectionKind::Loopback => {
                route.fails = saved.keys.is_some();
                saved.interface.clone().unwrap_or_default()
            }
        };
        Ok(route)
    }

    /// Starts activating the saved connection `connection` where [`Self::route`] puts it.
    /// Returns the active connection's number.
    fn begin(
        &mut self,
        connection: u32,
        device: Option<String>,
        access_point: Option<u32>,
    ) -> Result<(u32, Vec<Signal>), Refusal> {
        let Route {
            kind,
            device,
            access_point_number,
            fails,
        } = self.route(connection, device, access_point)?;
        let mut signals = Vec::new();
        if kind == ConnectionKind::WireGuard && self.device(&device).is_none() {
            let number = self.number();
            self.devices.push(Device {
                number,
                interface: device.clone(),
                kind: DeviceKind::WireGuard,
                state: DISCONNECTED,
                cable: true,
                ipv4: Vec::new(),
                ipv6: Vec::new(),
                active: None,
                last_scan: None,
            });
            signals.push(Signal::DeviceAdded(device_path(number)));
        }
        // what was up on the device, and this connection anywhere else, goes down for it
        let replaced: Vec<u32> = self
            .active
            .iter()
            .filter(|active| {
                active.connection == connection
                    || (kind.has_device()
                        && active.device == device
                        && self.kind_of(active).is_some_and(ConnectionKind::has_device))
            })
            .map(|active| active.number)
            .collect();
        for number in replaced {
            signals.extend(self.drop_active(number));
        }
        let number = self.number();
        self.active.push(Active {
            number,
            connection,
            device: device.clone(),
            state: ACTIVE_ACTIVATING,
            access_point: access_point_number,
            fails,
            given: false,
        });
        if kind.has_device()
            && let Some(device) = self.device_mut(&device)
        {
            device.active = Some(number);
            device.state = PREPARE;
        }
        Ok((number, signals))
    }

    /// Moves the device of an activating connection to `state`; false once the activation is
    /// gone, replaced or taken down meanwhile.
    fn step(&mut self, active: u32, state: u32) -> bool {
        let Some(device) = self
            .active(active)
            .filter(|active| active.state == ACTIVE_ACTIVATING)
            .map(|active| active.device.clone())
        else {
            return false;
        };
        if let Some(device) = self
            .device_mut(&device)
            .filter(|device| device.active == Some(active))
        {
            device.state = state;
        }
        true
    }

    /// Completes an activation; false when it fails for want of the right password, which leaves
    /// its device waiting for one.
    fn finish(&mut self, active: u32) -> bool {
        let Some(entry) = self.active_mut(active) else {
            return true;
        };
        if entry.state != ACTIVE_ACTIVATING {
            return true;
        }
        let fails = entry.fails;
        if !fails {
            entry.state = ACTIVE_ACTIVATED;
        }
        let device = entry.device.clone();
        if let Some(device) = self
            .device_mut(&device)
            .filter(|device| device.active == Some(active))
        {
            device.state = if fails { NEED_AUTH } else { ACTIVATED };
        }
        !fails
    }

    /// What NetworkManager asks the secret agent for while `active` waits for a secret; `None`
    /// once the activation isn't waiting any more.
    fn secret_ask(&self, active: u32) -> Option<Ask> {
        let entry = self
            .active(active)
            .filter(|entry| entry.state == ACTIVE_ACTIVATING)?;
        let saved = self.connection(entry.connection)?;
        let (setting, hints) = if let Some(keys) = &saved.keys {
            let peer = keys
                .peer
                .iter()
                .map(|(public_key, _)| format!("peers.{public_key}.preshared-key"));
            (
                "wireguard",
                ["private-key".to_owned()].into_iter().chain(peer).collect(),
            )
        } else {
            let access_point = self.access_point_of(entry)?;
            let (setting, hint) = match access_point.security {
                Security::Enterprise => ("802-1x", "password"),
                Security::Wep => ("802-11-wireless-security", "wep-key0"),
                _ => ("802-11-wireless-security", "psk"),
            };
            (setting, vec![hint.to_owned()])
        };
        // a saved secret that failed, or one the agent gave that did, is the last one that was wrong
        let rejected = entry.given || saved.password.is_some();
        Some(Ask {
            settings: settings(saved, self),
            path: saved_path(saved.number),
            setting,
            hints,
            flags: ALLOW_INTERACTION | if rejected { REQUEST_NEW } else { 0 },
        })
    }

    fn access_point_of(&self, active: &Active) -> Option<&AccessPoint> {
        self.access_points
            .iter()
            .find(|access_point| Some(access_point.number) == active.access_point)
    }

    /// Takes what the agent gave for `active`: whether it is what the connection needs (the
    /// network's password, a `WireGuard` profile's keys), which lets the activation go on.
    fn give(&mut self, active: u32, given: Given) -> bool {
        let right = match given {
            Given::Password(secret) => self
                .active(active)
                .and_then(|entry| self.access_point_of(entry))
                .is_none_or(|access_point| {
                    access_point
                        .password
                        .as_ref()
                        .is_none_or(|password| *password == secret)
                }),
            Given::WireGuard(setting) => self
                .active(active)
                .and_then(|entry| self.connection(entry.connection))
                .and_then(|saved| saved.keys.as_ref())
                .is_some_and(|keys| keys.accepts(&setting)),
        };
        let Some(entry) = self.active_mut(active) else {
            return false;
        };
        entry.given = true;
        if right {
            entry.fails = false;
        }
        right
    }

    /// Fails an activation that found no password.
    fn fail(&mut self, active: u32) {
        let Some(entry) = self
            .active_mut(active)
            .filter(|entry| entry.state == ACTIVE_ACTIVATING)
        else {
            return;
        };
        entry.state = ACTIVE_DEACTIVATED;
        let device = entry.device.clone();
        if let Some(device) = self
            .device_mut(&device)
            .filter(|device| device.active == Some(active))
        {
            device.state = FAILED;
        }
    }

    /// Starts taking an active connection down; false when there's no such connection.
    fn deactivating(&mut self, active: u32) -> bool {
        let Some(entry) = self.active_mut(active) else {
            return false;
        };
        entry.state = ACTIVE_DEACTIVATING;
        let device = entry.device.clone();
        if let Some(device) = self
            .device_mut(&device)
            .filter(|device| device.active == Some(active))
        {
            device.state = DEACTIVATING;
        }
        true
    }

    /// Removes an active connection, and the VPNs riding on it; a `WireGuard` device goes with its
    /// connection.
    fn drop_active(&mut self, active: u32) -> Vec<Signal> {
        let Some(index) = self.active.iter().position(|entry| entry.number == active) else {
            return Vec::new();
        };
        let entry = self.active.remove(index);
        let mut signals = Vec::new();
        let (wireless_enabled, networking_enabled) =
            (self.wireless_enabled, self.networking_enabled);
        let Some(position) = self
            .devices
            .iter()
            .position(|device| device.active == Some(active))
        else {
            return signals;
        };
        let riding: Vec<u32> = self
            .active
            .iter()
            .filter(|other| {
                other.device == entry.device && self.kind_of(other) == Some(ConnectionKind::Vpn)
            })
            .map(|other| other.number)
            .collect();
        self.active.retain(|other| !riding.contains(&other.number));
        if let Some(device) = self.devices.get_mut(position) {
            device.active = None;
            device.state = base_state(device, wireless_enabled, networking_enabled);
            if device.kind == DeviceKind::WireGuard {
                signals.push(Signal::DeviceRemoved(device_path(device.number)));
                self.devices.remove(position);
            }
        }
        signals
    }

    /// The saved Wi-Fi connections that connect on their own, each on its device with the
    /// network in range.
    fn autoconnect(&self) -> Vec<(u32, String)> {
        self.devices
            .iter()
            .filter(|device| device.kind == DeviceKind::Wifi && device.active.is_none())
            .filter_map(|device| {
                let best = self
                    .visible_access_points(&device.interface)
                    .filter(|access_point| {
                        self.connections.iter().any(|saved| {
                            saved.autoconnect
                                && saved.ssid.as_deref() == Some(access_point.ssid.as_str())
                        })
                    })
                    .max_by_key(|access_point| access_point.strength)?;
                let saved = self.connections.iter().find(|saved| {
                    saved.autoconnect && saved.ssid.as_deref() == Some(best.ssid.as_str())
                })?;
                Some((saved.number, device.interface.clone()))
            })
            .collect()
    }

    /// NetworkManager's `Enable`: asleep, it deactivates every connection and leaves the devices
    /// unmanaged; awake, they are available again.
    fn set_networking(&mut self, enabled: bool) -> Vec<Signal> {
        self.networking_enabled = enabled;
        let mut signals = Vec::new();
        if !enabled {
            let active: Vec<u32> = self
                .active
                .iter()
                .filter(|active| self.kind_of(active) != Some(ConnectionKind::Loopback))
                .map(|active| active.number)
                .collect();
            for number in active {
                signals.extend(self.drop_active(number));
            }
        }
        let wireless_enabled = self.wireless_enabled;
        for device in &mut self.devices {
            if device.active.is_none() {
                device.state = base_state(device, wireless_enabled, enabled);
            }
        }
        signals
    }

    fn set_wireless(&mut self, enabled: bool) -> Vec<Signal> {
        let networking_enabled = self.networking_enabled;
        let enabled = enabled && self.wireless_hardware_enabled;
        self.wireless_enabled = enabled;
        let mut signals = Vec::new();
        let up: Vec<u32> = self
            .devices
            .iter()
            .filter(|device| device.kind == DeviceKind::Wifi)
            .filter_map(|device| device.active)
            .collect();
        if !enabled {
            for active in up {
                signals.extend(self.drop_active(active));
            }
        }
        for device in &mut self.devices {
            if device.kind == DeviceKind::Wifi && device.active.is_none() {
                device.state = base_state(device, enabled, networking_enabled);
            }
        }
        signals
    }

    /// A scan on `device` finished: it finds what was kept for it, and strengths move a little.
    fn scanned(&mut self, device: &str) -> Vec<Signal> {
        self.scans += 1;
        let scans = self.scans;
        let at = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let Some(device_number) = self.device_mut(device).map(|scanning| {
            scanning.last_scan = Some(at);
            scanning.number
        }) else {
            return Vec::new();
        };
        let mut signals = Vec::new();
        for access_point in &mut self.access_points {
            if access_point.device != device {
                continue;
            }
            if !access_point.visible {
                access_point.visible = true;
                signals.push(Signal::AccessPointAdded {
                    device: device_path(device_number),
                    access_point: access_point_path(access_point.number),
                });
            }
            let wobble = [0, 3, -2, 1, -3, 2];
            let number = usize::try_from(access_point.number).unwrap_or_default();
            let index = (scans + number) % wobble.len();
            let change = wobble.get(index).copied().unwrap_or_default();
            access_point.strength = access_point.strength.saturating_add_signed(change).min(100);
        }
        signals
    }

    fn add_wifi(&mut self, ssid: String, password: Option<String>) -> (u32, Signal) {
        let number = self.number();
        self.connections.push(Saved {
            number,
            id: ssid.clone(),
            uuid: uuid(number),
            kind: ConnectionKind::Wifi,
            autoconnect: true,
            ssid: Some(ssid),
            password,
            interface: None,
            keys: None,
            ipv4: Vec::new(),
            ipv6: Vec::new(),
            unsaved: false,
            frequency: None,
        });
        (number, Signal::NewConnection(saved_path(number)))
    }

    fn delete(&mut self, connection: u32) -> Vec<Signal> {
        let up: Vec<u32> = self
            .active
            .iter()
            .filter(|active| active.connection == connection)
            .map(|active| active.number)
            .collect();
        let mut signals = Vec::new();
        for active in up {
            signals.extend(self.drop_active(active));
        }
        self.connections.retain(|saved| saved.number != connection);
        signals.push(Signal::ConnectionRemoved(saved_path(connection)));
        signals
    }
}

/// The state of a device without a connection.
fn base_state(device: &Device, wireless_enabled: bool, networking_enabled: bool) -> u32 {
    if !networking_enabled && device.kind != DeviceKind::Loopback {
        return UNMANAGED;
    }
    let usable = match device.kind {
        DeviceKind::Ethernet => device.cable,
        DeviceKind::Wifi => wireless_enabled,
        DeviceKind::WireGuard | DeviceKind::Loopback => true,
    };
    if usable { DISCONNECTED } else { UNAVAILABLE }
}

/// `Ip4Config.NameserverData`: one server.
fn nameserver_data(address: &str) -> Variant<'static> {
    Variant::from(vec![HashMap::from([(
        "address",
        Variant::from(address.to_owned()),
    )])])
}

fn address_data(addresses: &[Address]) -> Variant<'static> {
    let entries: Vec<HashMap<&str, Variant<'static>>> = addresses
        .iter()
        .map(|(address, prefix)| {
            HashMap::from([
                ("address", Variant::from(address.clone())),
                ("prefix", Variant::from(*prefix)),
            ])
        })
        .collect();
    Variant::from(entries)
}

fn render(model: &Model) -> Tree {
    let mut tree = Tree::default();
    render_manager(&mut tree, model);
    render_agent_manager(&mut tree);
    render_settings(&mut tree, model);
    for device in &model.devices {
        render_device(&mut tree, model, device);
    }
    // NetworkManager has objects only for the access points its devices see
    let seen = model
        .access_points
        .iter()
        .filter(|access_point| model.wireless_enabled && access_point.visible);
    for access_point in seen {
        let (flags, wpa, rsn) = access_point.security.flags();
        tree.add(
            &access_point_path(access_point.number),
            ACCESS_POINT,
            props([
                ("Flags", Variant::from(flags)),
                ("WpaFlags", Variant::from(wpa)),
                ("RsnFlags", Variant::from(rsn)),
                ("Ssid", Variant::from(access_point.ssid.as_bytes().to_vec())),
                ("Frequency", Variant::from(access_point.frequency)),
                ("HwAddress", Variant::from(mac(access_point.number))),
                ("Mode", Variant::from(2_u32)),
                ("MaxBitrate", Variant::from(866_000_u32)),
                ("Bandwidth", Variant::from(80_u32)),
                ("Strength", Variant::from(access_point.strength)),
                ("LastSeen", Variant::from(-1_i32)),
            ]),
        );
    }
    let primary = model.primary().map(|active| active.number);
    for active in &model.active {
        render_active(&mut tree, model, active, primary == Some(active.number));
    }
    tree
}

fn render_manager(tree: &mut Tree, model: &Model) {
    let primary = model.primary().map(|active| active.number);
    let state = model.state();
    tree.add(
        NM_PATH,
        NM,
        props([
            ("Version", Variant::from("1.52.0")),
            ("State", Variant::from(state)),
            ("Connectivity", Variant::from(model.connectivity())),
            ("ConnectivityCheckAvailable", Variant::from(true)),
            ("ConnectivityCheckEnabled", Variant::from(true)),
            ("NetworkingEnabled", Variant::from(model.networking_enabled)),
            ("WirelessEnabled", Variant::from(model.wireless_enabled)),
            (
                "WirelessHardwareEnabled",
                Variant::from(model.wireless_hardware_enabled),
            ),
            ("WwanEnabled", Variant::from(false)),
            ("WwanHardwareEnabled", Variant::from(false)),
            ("Startup", Variant::from(false)),
            ("Metered", Variant::from(model.metered.nm())),
            (
                "PrimaryConnection",
                path_value(&primary.map_or_else(|| "/".to_owned(), active_path)),
            ),
            (
                "PrimaryConnectionType",
                Variant::from(
                    model
                        .primary()
                        .and_then(|active| model.kind_of(active))
                        .map_or("", ConnectionKind::nm),
                ),
            ),
            (
                "Devices",
                paths_value(device_paths(model).iter().map(String::as_str)),
            ),
            (
                "AllDevices",
                paths_value(device_paths(model).iter().map(String::as_str)),
            ),
            (
                "ActiveConnections",
                paths_value(
                    model
                        .active
                        .iter()
                        .map(|active| active_path(active.number))
                        .collect::<Vec<_>>()
                        .iter()
                        .map(String::as_str),
                ),
            ),
        ]),
    );
}

fn render_agent_manager(tree: &mut Tree) {
    tree.add(AGENT_MANAGER_PATH, AGENT_MANAGER, Props::new());
}

fn render_settings(tree: &mut Tree, model: &Model) {
    let saved_paths: Vec<String> = model
        .connections
        .iter()
        .map(|saved| saved_path(saved.number))
        .collect();
    tree.add(
        SETTINGS_PATH,
        SETTINGS,
        props([
            (
                "Connections",
                paths_value(saved_paths.iter().map(String::as_str)),
            ),
            ("Hostname", Variant::from("headless")),
            ("CanModify", Variant::from(true)),
        ]),
    );
    for saved in &model.connections {
        tree.add(
            &saved_path(saved.number),
            CONNECTION,
            props([
                (
                    "Unsaved",
                    Variant::from(saved.unsaved || saved.kind == ConnectionKind::Loopback),
                ),
                ("Flags", Variant::from(0_u32)),
                (
                    "Filename",
                    Variant::from(format!(
                        "/etc/NetworkManager/system-connections/{}.nmconnection",
                        saved.id
                    )),
                ),
            ]),
        );
    }
}

/// `NMDeviceStateReason` of a device's last state change: `failed` while it is failed, which is
/// for want of the right password unless a test says otherwise.
fn state_reason(state: u32, failed: u32) -> u32 {
    if state == FAILED { failed } else { 0 }
}

fn device_paths(model: &Model) -> Vec<String> {
    model
        .devices
        .iter()
        .map(|device| device_path(device.number))
        .collect()
}

fn render_device(tree: &mut Tree, model: &Model, device: &Device) {
    let path = device_path(device.number);
    let connected = device.state == ACTIVATED;
    let (addresses4, addresses6) = match model
        .connection_of(device)
        .filter(|saved| saved.kind == ConnectionKind::WireGuard)
    {
        Some(saved) => (&saved.ipv4, &saved.ipv6),
        None => (&device.ipv4, &device.ipv6),
    };
    let ip4 = (connected && !addresses4.is_empty()).then(|| ip4_path(device.number));
    let ip6 = (connected && !addresses6.is_empty()).then(|| ip6_path(device.number));
    let available: Vec<String> = model
        .connections
        .iter()
        .filter(|saved| match (device.kind, saved.kind) {
            (DeviceKind::Wifi, ConnectionKind::Wifi)
            | (DeviceKind::Ethernet, ConnectionKind::Ethernet) => true,
            (DeviceKind::WireGuard | DeviceKind::Loopback, _) => {
                saved.interface.as_deref() == Some(device.interface.as_str())
            }
            _ => false,
        })
        .map(|saved| saved_path(saved.number))
        .collect();
    let (driver, mtu) = match device.kind {
        DeviceKind::Loopback => ("unknown", 65536_u32),
        DeviceKind::Ethernet => ("e1000e", 1500),
        DeviceKind::Wifi => ("iwlwifi", 1500),
        DeviceKind::WireGuard => ("wireguard", 1420),
    };
    tree.add(
        &path,
        DEVICE,
        props([
            ("Interface", Variant::from(device.interface.clone())),
            ("IpInterface", Variant::from(device.interface.clone())),
            ("Driver", Variant::from(driver)),
            ("DeviceType", Variant::from(device.kind.nm())),
            ("State", Variant::from(device.state)),
            (
                "StateReason",
                Variant::from((device.state, state_reason(device.state, model.fail_reason))),
            ),
            ("Managed", Variant::from(true)),
            ("Autoconnect", Variant::from(true)),
            ("Real", Variant::from(true)),
            ("Mtu", Variant::from(mtu)),
            ("HwAddress", Variant::from(mac(device.number))),
            ("Ip4Config", path_value(ip4.as_deref().unwrap_or("/"))),
            ("Ip6Config", path_value(ip6.as_deref().unwrap_or("/"))),
            (
                "ActiveConnection",
                path_value(&device.active.map_or_else(|| "/".to_owned(), active_path)),
            ),
            (
                "AvailableConnections",
                paths_value(available.iter().map(String::as_str)),
            ),
        ]),
    );
    render_kind(tree, model, device, &path);
    if let Some(ip4) = ip4 {
        tree.add(
            &ip4,
            IP4,
            ip_props(
                addresses4,
                "192.168.0.1",
                ("NameserverData", nameserver_data("192.168.0.1")),
            ),
        );
    }
    if let Some(ip6) = ip6 {
        tree.add(
            &ip6,
            IP6,
            ip_props(
                addresses6,
                "fe80::1",
                (
                    "Nameservers",
                    Variant::from(vec![vec![
                        0xfe_u8, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
                    ]]),
                ),
            ),
        );
    }
}

/// The interface of a device's own kind.
fn render_kind(tree: &mut Tree, model: &Model, device: &Device, path: &str) {
    let connected = device.state == ACTIVATED;
    match device.kind {
        DeviceKind::Ethernet => tree.add(
            path,
            WIRED,
            props([
                ("HwAddress", Variant::from(mac(device.number))),
                (
                    "Speed",
                    Variant::from(if device.cable { 1000_u32 } else { 0 }),
                ),
                ("Carrier", Variant::from(device.cable)),
            ]),
        ),
        DeviceKind::Wifi => {
            let visible: Vec<String> = model
                .visible_access_points(&device.interface)
                .map(|access_point| access_point_path(access_point.number))
                .collect();
            let current = model
                .active
                .iter()
                .find(|active| device.active == Some(active.number))
                .and_then(|active| active.access_point)
                .filter(|_| connected)
                .map_or_else(|| "/".to_owned(), access_point_path);
            let last_scan = device
                .last_scan
                .and_then(|at| i64::try_from(at).ok())
                .unwrap_or(-1);
            tree.add(
                path,
                WIRELESS,
                props([
                    ("HwAddress", Variant::from(mac(device.number))),
                    ("Mode", Variant::from(2_u32)),
                    (
                        "Bitrate",
                        Variant::from(if connected { 866_000_u32 } else { 0 }),
                    ),
                    (
                        "AccessPoints",
                        paths_value(visible.iter().map(String::as_str)),
                    ),
                    ("ActiveAccessPoint", path_value(&current)),
                    ("WirelessCapabilities", Variant::from(0x0fff_u32)),
                    ("LastScan", Variant::from(last_scan)),
                ]),
            );
        }
        DeviceKind::WireGuard => tree.add(
            path,
            WIREGUARD,
            props([
                ("PublicKey", Variant::from(vec![0_u8; 32])),
                ("ListenPort", Variant::from(51820_u16)),
                ("FwMark", Variant::from(0_u32)),
            ]),
        ),
        DeviceKind::Loopback => {}
    }
}

fn ip_props(addresses: &[Address], gateway: &str, nameservers: (&str, Variant<'static>)) -> Props {
    props([
        ("AddressData", address_data(addresses)),
        ("Gateway", Variant::from(gateway.to_owned())),
        nameservers,
        ("Domains", Variant::from(Vec::<String>::new())),
        ("Searches", Variant::from(Vec::<String>::new())),
    ])
}

impl Model {
    fn connection_of(&self, device: &Device) -> Option<&Saved> {
        let active = self.active(device.active?)?;
        self.connection(active.connection)
    }
}

fn render_active(tree: &mut Tree, model: &Model, active: &Active, primary: bool) {
    let Some(saved) = model.connection(active.connection) else {
        return;
    };
    let path = active_path(active.number);
    let device = model.device(&active.device);
    let with_ip = |ip: fn(u32) -> String| {
        device
            .filter(|device| device.active == Some(active.number) && device.state == ACTIVATED)
            .map_or_else(|| "/".to_owned(), |device| ip(device.number))
    };
    let has_ipv6 = device.is_some_and(|device| !device.ipv6.is_empty());
    // NM_ACTIVATION_STATE_FLAG_EXTERNAL for loopback, which NetworkManager finds rather than makes
    let flags = if saved.kind == ConnectionKind::Loopback {
        0x80_u32
    } else {
        0
    };
    tree.add(
        &path,
        ACTIVE,
        props([
            ("Connection", path_value(&saved_path(saved.number))),
            (
                "SpecificObject",
                path_value(
                    &active
                        .access_point
                        .map_or_else(|| "/".to_owned(), access_point_path),
                ),
            ),
            ("Id", Variant::from(saved.id.clone())),
            ("Uuid", Variant::from(saved.uuid.clone())),
            ("Type", Variant::from(saved.kind.nm())),
            (
                "Devices",
                paths_value(
                    device
                        .map(|device| device_path(device.number))
                        .iter()
                        .map(String::as_str),
                ),
            ),
            ("State", Variant::from(active.state)),
            ("StateFlags", Variant::from(flags)),
            ("Default", Variant::from(primary)),
            ("Default6", Variant::from(primary && has_ipv6)),
            ("Ip4Config", path_value(&with_ip(ip4_path))),
            ("Ip6Config", path_value(&with_ip(ip6_path))),
            ("Vpn", Variant::from(saved.kind == ConnectionKind::Vpn)),
            ("Controller", path_value("/")),
        ]),
    );
    if saved.kind == ConnectionKind::Vpn {
        // NMVpnConnectionState
        let state: u32 = match active.state {
            ACTIVE_ACTIVATING => 3,
            ACTIVE_ACTIVATED => 5,
            _ => 7,
        };
        tree.add(
            &path,
            VPN,
            props([
                ("VpnState", Variant::from(state)),
                ("Banner", Variant::from("")),
            ]),
        );
    }
}

impl WireGuardKeys {
    /// Whether a reply's `wireguard` dictionary holds what NetworkManager would take: the private
    /// key as a string, and the peer's pre-shared key in `peers`, an `aa{sv}` of dictionaries with
    /// `public-key` and `preshared-key`.
    fn accepts(&self, setting: &HashMap<String, OwnedVariant>) -> bool {
        let text = |value: Option<&OwnedVariant>| {
            value.and_then(|value| String::try_from(value.clone()).ok())
        };
        if text(setting.get("private-key")).as_deref() != Some(self.private_key.as_str()) {
            return false;
        }
        let Some((public_key, preshared_key)) = &self.peer else {
            return true;
        };
        let peers = setting
            .get("peers")
            .and_then(|peers| Vec::<HashMap<String, OwnedVariant>>::try_from(peers.clone()).ok())
            .unwrap_or_default();
        peers.iter().any(|peer| {
            text(peer.get("public-key")).as_deref() == Some(public_key.as_str())
                && text(peer.get("preshared-key")).as_deref() == Some(preshared_key.as_str())
        })
    }
}

/// The keys a `WireGuard` scenario connection leaves to the agent; `peer` and `preshared-key` come
/// together.
fn wireguard_keys(
    id: &str,
    private_key: Option<String>,
    peer: Option<String>,
    preshared_key: Option<String>,
) -> Result<Option<WireGuardKeys>, Error> {
    let peer = match (peer, preshared_key) {
        (Some(peer), Some(preshared_key)) => Some((peer, preshared_key)),
        (None, None) => None,
        _ => {
            return Err(Error::Scenario {
                problem: format!("{id:?} needs `peer` and `preshared-key` together"),
            });
        }
    };
    Ok(private_key.map(|private_key| WireGuardKeys { private_key, peer }))
}

/// A saved connection's settings, as `GetSettings` returns them: without secrets.
fn settings(
    saved: &Saved,
    model: &Model,
) -> HashMap<&'static str, HashMap<&'static str, Variant<'static>>> {
    let mut connection = HashMap::from([
        ("id", Variant::from(saved.id.clone())),
        ("uuid", Variant::from(saved.uuid.clone())),
        ("type", Variant::from(saved.kind.nm())),
    ]);
    if !saved.autoconnect {
        connection.insert("autoconnect", Variant::from(false));
    }
    if let Some(interface) = &saved.interface {
        connection.insert("interface-name", Variant::from(interface.clone()));
    }
    let auto = || HashMap::from([("method", Variant::from("auto"))]);
    let mut settings = HashMap::from([
        ("connection", connection),
        ("ipv4", auto()),
        ("ipv6", auto()),
    ]);
    match saved.kind {
        ConnectionKind::Wifi => {
            let ssid = saved.ssid.clone().unwrap_or_default();
            let security = model
                .access_points
                .iter()
                .find(|access_point| access_point.ssid == ssid)
                .and_then(|access_point| access_point.security.key_management());
            settings.insert(
                "802-11-wireless",
                HashMap::from([
                    ("ssid", Variant::from(ssid.into_bytes())),
                    ("mode", Variant::from("infrastructure")),
                ]),
            );
            if let Some(key_management) = security {
                settings.insert(
                    "802-11-wireless-security",
                    HashMap::from([("key-mgmt", Variant::from(key_management))]),
                );
            }
            if security == Some("wpa-eap") {
                settings.insert(
                    "802-1x",
                    HashMap::from([
                        ("eap", Variant::from(vec!["peap".to_owned()])),
                        ("identity", Variant::from("alice")),
                    ]),
                );
            }
        }
        ConnectionKind::Ethernet => {
            settings.insert("802-3-ethernet", HashMap::new());
        }
        ConnectionKind::Vpn => {
            settings.insert(
                "vpn",
                HashMap::from([(
                    "service-type",
                    Variant::from("org.freedesktop.NetworkManager.openvpn"),
                )]),
            );
        }
        ConnectionKind::WireGuard => {
            let mut wireguard = HashMap::from([("listen-port", Variant::from(51820_u32))]);
            if let Some(keys) = &saved.keys {
                // 1: NM_SETTING_SECRET_FLAG_AGENT_OWNED
                wireguard.insert("private-key-flags", Variant::from(1_u32));
                let peers: Vec<HashMap<String, Variant<'static>>> = keys
                    .peer
                    .iter()
                    .map(|(public_key, _)| {
                        HashMap::from([
                            ("public-key".to_owned(), Variant::from(public_key.clone())),
                            ("preshared-key-flags".to_owned(), Variant::from(1_u32)),
                        ])
                    })
                    .collect();
                wireguard.insert("peers", Variant::from(peers));
            }
            settings.insert("wireguard", wireguard);
        }
        ConnectionKind::Loopback => {}
    }
    settings
}

const METHODS: &[Method] = &[
    Method::new(NM, "ActivateConnection", &["o", "o", "o"], &["o"]),
    Method::new(
        NM,
        "AddAndActivateConnection2",
        &["a{sa{sv}}", "o", "o", "a{sv}"],
        &["o", "o", "a{sv}"],
    ),
    Method::new(NM, "DeactivateConnection", &["o"], &[]),
    Method::new(NM, "Enable", &["b"], &[]),
    Method::new(NM, "GetDevices", &[], &["ao"]),
    Method::new(NM, "GetAllDevices", &[], &["ao"]),
    Method::new(NM, "GetDeviceByIpIface", &["s"], &["o"]),
    Method::new(NM, "CheckConnectivity", &[], &["u"]),
    Method::new(NM, "state", &[], &["u"]),
    Method::new(SETTINGS, "ListConnections", &[], &["ao"]),
    Method::new(SETTINGS, "GetConnectionByUuid", &["s"], &["o"]),
    Method::new(CONNECTION, "GetSettings", &[], &["a{sa{sv}}"]),
    Method::new(
        CONNECTION,
        "Update2",
        &["a{sa{sv}}", "u", "a{sv}"],
        &["a{sv}"],
    ),
    Method::new(CONNECTION, "Save", &[], &[]),
    Method::new(CONNECTION, "Delete", &[], &[]),
    Method::new(DEVICE, "Disconnect", &[], &[]),
    Method::new(AGENT_MANAGER, "RegisterWithCapabilities", &["s", "u"], &[]),
    Method::new(AGENT_MANAGER, "Unregister", &[], &[]),
    Method::new(WIRELESS, "RequestScan", &["a{sv}"], &[]),
    Method::new(WIRELESS, "GetAccessPoints", &[], &["ao"]),
    Method::new(WIRELESS, "GetAllAccessPoints", &[], &["ao"]),
];

/// Serves `model` on the bus at `address` and takes NetworkManager's name there.
async fn serve(address: &str, model: Model) -> Result<Arc<Served<Model>>, Error> {
    let (connection, calls) = bus::connect(address).await?;
    let served = Served::new(
        connection,
        model,
        Spec {
            name: "NetworkManager",
            render,
            methods: METHODS,
            object_manager: None,
            quiet: &[],
            unannounced: &[],
        },
    );
    bus::serve(Arc::clone(&served), calls, handle);
    served.own(NM).await?;
    Ok(served)
}

/// Starts the fake on the bus at `address`.
pub(crate) async fn start(
    address: &str,
    scenario: Scenario,
    registry: &Registry,
) -> Result<(), Error> {
    let served = serve(address, Model::new(scenario)?).await?;
    registry.register(Fake::new("network", vec![Arc::new(Restored(served))]));
    Ok(())
}

/// The fake as the control protocol resets it: the activations and the Wi-Fi switch go back to the
/// scenario's, and what changed is announced.
struct Restored(Arc<Served<Model>>);

impl Part for Restored {
    fn tape(&self) -> &Tape {
        Part::tape(&*self.0)
    }

    fn vanish(&self) -> Boxed<'_, Result<(), String>> {
        Part::vanish(&*self.0)
    }

    fn back(&self) -> Boxed<'_, Result<(), String>> {
        Part::back(&*self.0)
    }

    #[cfg(test)]
    fn handled(&self) -> Vec<(String, String, String, String)> {
        Part::handled(&*self.0)
    }

    fn reset(&self) -> Boxed<'_, ()> {
        Box::pin(async move {
            match self.0.change(Model::reset).await {
                Ok(signals) => announce(&self.0, signals).await,
                Err(refusal) => warn!(reason = refusal.1, "network: the reset was refused"),
            }
        })
    }
}

/// What a `GetSecrets` call returns, once it does.
pub type Answered = zbus::Result<HashMap<String, HashMap<String, OwnedVariant>>>;

/// A NetworkManager on the bus at an address, until the runtime that started it ends or it is
/// stopped. The methods are for tests: each changes the fake as a real NetworkManager would change
/// on its own, and announces it, except where noted.
#[derive(Debug)]
pub struct NetworkManager {
    served: Arc<Served<Model>>,
}

impl NetworkManager {
    /// Connects to the bus at `address` and takes NetworkManager's name there, on the runtime this
    /// is called in, with the objects of `scenario`, the text of a scenario file's `[network]`
    /// section without its header. The calls clients make arrive on the returned receiver.
    ///
    /// # Errors
    ///
    /// When the scenario doesn't parse or doesn't hold together, the bus can't be reached, or the
    /// name has an owner.
    pub async fn start(
        address: &str,
        scenario: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ClientCall>), Error> {
        let scenario = toml::from_str(scenario).map_err(|source| Error::Parse {
            scenario: "the network scenario".to_owned(),
            source,
        })?;
        let (calls, received) = mpsc::unbounded_channel();
        let mut model = Model::new(scenario)?;
        model.calls = Some(calls);
        let served = serve(address, model).await?;
        Ok((Self { served }, received))
    }

    /// Leaves the bus, as NetworkManager does when it stops.
    pub async fn stop(self) {
        if let Err(error) = self.served.connection().clone().close().await {
            debug!(%error, "the connection didn't close cleanly");
        }
    }

    /// The path of the device `interface`.
    pub fn device_path(&self, interface: &str) -> Option<String> {
        self.served.read(|model| {
            model
                .device(interface)
                .map(|device| device_path(device.number))
        })
    }

    /// The path of the saved connection `id`.
    pub fn saved_path(&self, id: &str) -> Option<String> {
        self.served.read(|model| {
            let saved = model.connections.iter().find(|saved| saved.id == id);
            saved.map(|saved| saved_path(saved.number))
        })
    }

    /// The path of the active connection of the saved connection `id`.
    pub fn active_path(&self, id: &str) -> Option<String> {
        self.served
            .read(|model| model.active_of(id).map(active_path))
    }

    /// The path of the access point of network `ssid` on `frequency`.
    pub fn access_point_path(&self, ssid: &str, frequency: u32) -> Option<String> {
        self.served.read(|model| {
            let found = model.access_points.iter().find(|access_point| {
                access_point.ssid == ssid && access_point.frequency == frequency
            });
            found.map(|access_point| access_point_path(access_point.number))
        })
    }

    /// The unique name of the secret agent that is registered.
    pub fn agent(&self) -> Option<String> {
        self.served.read(|model| model.agent.clone())
    }

    async fn edit(
        &self,
        change: impl FnOnce(&mut Model) -> Result<Vec<Signal>, String>,
    ) -> Result<(), String> {
        let signals = self.served.change(change).await?;
        announce(&self.served, signals).await;
        Ok(())
    }

    /// Brings the saved connection `id` up at once, without the device's steps.
    ///
    /// # Errors
    ///
    /// When there is no such connection or it can't come up.
    pub async fn connect(&self, id: &str) -> Result<(), String> {
        self.edit(|model| {
            let number = model.saved_by_id(id)?;
            let access_point = model.access_point_on_start(number);
            let (active, signals) = model
                .begin(number, None, access_point)
                .map_err(|refusal| refusal.1)?;
            model.finish(active);
            Ok(signals)
        })
        .await
    }

    /// Starts the saved connection `id` as NetworkManager does on its own, without a call: its
    /// device goes through the steps of connecting.
    ///
    /// # Errors
    ///
    /// When there is no such connection or it can't come up.
    pub async fn autoconnect(&self, id: &str) -> Result<(), String> {
        let started = std::sync::Mutex::new(None);
        self.edit(|model| {
            let number = model.saved_by_id(id)?;
            let access_point = model.access_point_on_start(number);
            let (active, signals) = model
                .begin(number, None, access_point)
                .map_err(|refusal| refusal.1)?;
            *started
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(active);
            Ok(signals)
        })
        .await?;
        let active = started
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(active) = active {
            tokio::spawn(progress(Arc::clone(&self.served), active));
        }
        Ok(())
    }

    /// Takes the active connection of `id` down at once, and the VPNs riding on it.
    ///
    /// # Errors
    ///
    /// When the connection isn't active.
    pub async fn take_down(&self, id: &str) -> Result<(), String> {
        self.edit(|model| {
            let active = model
                .active_of(id)
                .ok_or_else(|| format!("{id} isn't active"))?;
            Ok(model.drop_active(active))
        })
        .await
    }

    /// Like [`Self::take_down`], but a device that goes away leaves the manager's `Devices`
    /// without a `DeviceRemoved`: a client learns of it by the property alone.
    ///
    /// # Errors
    ///
    /// When the connection isn't active.
    pub async fn take_down_without_device_removed(&self, id: &str) -> Result<(), String> {
        self.edit(|model| {
            let active = model
                .active_of(id)
                .ok_or_else(|| format!("{id} isn't active"))?;
            let mut signals = model.drop_active(active);
            signals.retain(|signal| !matches!(signal, Signal::DeviceRemoved(_)));
            Ok(signals)
        })
        .await
    }

    /// Fails the activation of `id` for want of its secrets: the device is `Failed`, with
    /// `NoSecrets` as the reason. [`Self::take_down`] ends it.
    ///
    /// # Errors
    ///
    /// When the connection isn't active.
    pub async fn fail(&self, id: &str) -> Result<(), String> {
        self.edit(|model| {
            let active = model
                .active_of(id)
                .ok_or_else(|| format!("{id} isn't active"))?;
            // an activation that was up fails as if it were still going up
            if let Some(entry) = model.active_mut(active) {
                entry.state = ACTIVE_ACTIVATING;
            }
            model.fail(active);
            Ok(Vec::new())
        })
        .await
    }

    /// Gives the device `interface` these IPv4 addresses (`address/prefix`) while it is connected.
    ///
    /// # Errors
    ///
    /// When an address doesn't parse or there is no such device.
    pub async fn set_ipv4(&self, interface: &str, addresses: &[&str]) -> Result<(), String> {
        let list: Vec<String> = addresses
            .iter()
            .map(|address| (*address).to_owned())
            .collect();
        self.edit(|model| {
            let parsed = self::addresses(&list).map_err(|error| error.to_string())?;
            let device = model
                .device_mut(interface)
                .ok_or_else(|| format!("no device {interface}"))?;
            device.ipv4 = parsed;
            Ok(Vec::new())
        })
        .await
    }

    /// Sets the strength of the access point of network `ssid` on `frequency`.
    ///
    /// # Errors
    ///
    /// When there is no such access point.
    pub async fn set_strength(
        &self,
        ssid: &str,
        frequency: u32,
        strength: u8,
    ) -> Result<(), String> {
        self.edit(|model| {
            let access_point = model
                .access_points
                .iter_mut()
                .find(|access_point| {
                    access_point.ssid == ssid && access_point.frequency == frequency
                })
                .ok_or_else(|| format!("no access point {ssid} on {frequency}"))?;
            access_point.strength = strength;
            Ok(Vec::new())
        })
        .await
    }

    /// What the connectivity check finds from now on.
    pub async fn set_connectivity(&self, connectivity: Connectivity) {
        self.served
            .change(|model| model.connectivity = connectivity)
            .await;
    }

    /// Saves a connection, given as the text of a scenario file's `[[connection]]` entry, and
    /// announces `NewConnection`.
    ///
    /// # Errors
    ///
    /// When the text doesn't parse or doesn't hold together.
    pub async fn add_connection(&self, connection: &str) -> Result<(), String> {
        let connection: ConnectionScenario =
            toml::from_str(connection).map_err(|error| error.to_string())?;
        self.edit(|model| {
            let number = model
                .save_connection(connection)
                .map_err(|error| error.to_string())?;
            Ok(vec![Signal::NewConnection(saved_path(number))])
        })
        .await
    }

    /// Renames the saved connection `id` without announcing anything; [`Self::updated`] tells.
    ///
    /// # Errors
    ///
    /// When there is no such connection.
    pub async fn rename_connection(&self, id: &str, name: &str) -> Result<(), String> {
        self.served
            .change_silently(|model| {
                let number = model.saved_by_id(id)?;
                let saved = model.connection_mut(number).ok_or("no such connection")?;
                name.clone_into(&mut saved.id);
                Ok(())
            })
            .await
    }

    /// Sends `Updated` for the saved connection `id`.
    ///
    /// # Errors
    ///
    /// When there is no such connection.
    pub async fn updated(&self, id: &str) -> Result<(), String> {
        let path = self
            .saved_path(id)
            .ok_or_else(|| format!("no connection {id}"))?;
        self.served.emit(&path, CONNECTION, "Updated", &()).await;
        Ok(())
    }

    /// `ActivateConnection` is recorded and never answered.
    pub async fn hang_on_activate(&self) {
        self.served
            .change(|model| model.hangs_on_activate = true)
            .await;
    }

    /// A device that fails carries the `NMDeviceStateReason` `reason` (7, no secrets, without
    /// this), as when a network is out of range (53) or DHCP fails (16).
    pub async fn fail_reason(&self, reason: u32) {
        self.served.change(|model| model.fail_reason = reason).await;
    }

    /// The next call of `member` is answered with the D-Bus error `error` and `message`.
    pub fn refuse(&self, member: &str, error: &str, message: &str) {
        Part::tape(&*self.served).add(Fault {
            member: member.to_owned(),
            property: None,
            action: Action::Fail {
                error: error.to_owned(),
                message: message.to_owned(),
            },
            times: Times::Count(1),
        });
    }

    /// `RequestScan` is recorded and never answered.
    pub async fn hang_on_scan(&self) {
        self.served.change(|model| model.hangs_on_scan = true).await;
    }

    /// `ListConnections` and `GetSettings` are never answered.
    pub async fn hang_on_saved(&self) {
        self.served
            .change(|model| model.hangs_on_saved = true)
            .await;
    }

    /// Setting `WirelessEnabled` is recorded, then done and answered `delay` later.
    pub async fn slow_wireless_enabled(&self, delay: Duration) {
        self.served
            .change(|model| model.slow_wireless_enabled = delay)
            .await;
    }

    /// A scan takes `time`, which is 1.5 s without this; it ends with the strengths moving.
    pub async fn scan_takes(&self, time: Duration) {
        self.served.change(|model| model.scan_time = time).await;
    }

    /// NetworkManager asks the registered agent for the secrets of `setting` of the saved
    /// connection `id`; the answer is what the call returns once it does, and an error without an
    /// agent.
    pub fn get_secrets(
        &self,
        id: &str,
        setting: &str,
        hints: &[&str],
        flags: u32,
    ) -> JoinHandle<Answered> {
        self.ask(self.served.connection(), id, setting, hints, flags)
    }

    /// [`Self::get_secrets`] from a connection other than NetworkManager's.
    pub fn ask(
        &self,
        from: &Connection,
        id: &str,
        setting: &str,
        hints: &[&str],
        flags: u32,
    ) -> JoinHandle<Answered> {
        let asked = self.served.read(|model| {
            let agent = model.agent.clone()?;
            let saved = model.connections.iter().find(|saved| saved.id == id)?;
            Some((agent, settings(saved, model), saved_path(saved.number)))
        });
        let (from, setting, hints) = (
            from.clone(),
            setting.to_owned(),
            hints
                .iter()
                .map(|hint| (*hint).to_owned())
                .collect::<Vec<_>>(),
        );
        tokio::spawn(async move {
            let (agent, settings, path) = asked.ok_or_else(|| {
                zbus::Error::Failure(format!(
                    "no agent is registered, or no connection {setting}"
                ))
            })?;
            let body = (settings, bus::object_path(&path), setting, hints, flags);
            let reply = from
                .call_method(Some(agent), AGENT_PATH, Some(AGENT), "GetSecrets", &body)
                .await?;
            reply.body().deserialize()
        })
    }

    /// NetworkManager gives up on the secrets of `setting` of the saved connection `id`.
    ///
    /// # Errors
    ///
    /// When there is no agent or connection, or the agent refuses.
    pub async fn cancel_get_secrets(&self, id: &str, setting: &str) -> Result<(), String> {
        let (agent, path) = self
            .served
            .read(|model| {
                let saved = model.connections.iter().find(|saved| saved.id == id)?;
                Some((model.agent.clone()?, saved_path(saved.number)))
            })
            .ok_or("no agent is registered, or no such connection")?;
        self.served
            .connection()
            .call_method(
                Some(agent),
                AGENT_PATH,
                Some(AGENT),
                "CancelGetSecrets",
                &(bus::object_path(&path), setting),
            )
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

impl Model {
    fn saved_by_id(&self, id: &str) -> Result<u32, String> {
        self.connections
            .iter()
            .find(|saved| saved.id == id)
            .map(|saved| saved.number)
            .ok_or_else(|| format!("no connection {id}"))
    }

    /// The number of the active connection of the saved connection `id`.
    fn active_of(&self, id: &str) -> Option<u32> {
        self.active
            .iter()
            .find(|active| {
                self.connection(active.connection)
                    .is_some_and(|saved| saved.id == id)
            })
            .map(|active| active.number)
    }
}

async fn handle(served: Arc<Served<Model>>, call: Call) -> Reply {
    match call.interface.as_str() {
        NM => manager_call(&served, &call).await,
        SETTINGS | CONNECTION => settings_call(&served, &call).await,
        DEVICE | WIRELESS => device_call(&served, &call).await,
        AGENT_MANAGER => agent_manager_call(&served, &call).await,
        PROPERTIES if call.member == "Set" => set(&served, &call).await,
        _ => call.unknown(),
    }
}

async fn manager_call(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    match (call.interface.as_str(), call.member.as_str()) {
        (NM, "ActivateConnection") => activate(served, call).await,
        (NM, "Enable") => match call.args::<(bool,)>() {
            Ok((enabled,)) => {
                served.read(|model| model.record(ClientCall::SetNetworkingEnabled(enabled)));
                let signals = served.change(|model| model.set_networking(enabled)).await;
                announce(served, signals).await;
                if enabled {
                    autoconnect(served).await;
                }
                call.done()
            }
            Err(reply) => reply,
        },
        (NM, "AddAndActivateConnection2") => add_and_activate(served, call).await,
        (NM, "DeactivateConnection") => match call.args::<(OwnedObjectPath,)>() {
            Ok((active,)) => {
                served.read(|model| model.record(ClientCall::Deactivate(active.to_string())));
                match number(active.as_str(), &format!("{NM_PATH}/ActiveConnection")) {
                    Some(active) if served.read(|model| model.active(active).is_some()) => {
                        tokio::spawn(deactivate(Arc::clone(served), active));
                        call.done()
                    }
                    _ => call.fail(NOT_ACTIVE, "the connection is not active"),
                }
            }
            Err(reply) => reply,
        },
        (NM, "GetDevices" | "GetAllDevices") => call.ok(&served.read(|model| {
            device_paths(model)
                .iter()
                .map(|path| bus::object_path(path))
                .collect::<Vec<_>>()
        })),
        (NM, "GetDeviceByIpIface") => match call.args::<(String,)>() {
            Ok((interface,)) => match served.read(|model| {
                model
                    .device(&interface)
                    .map(|device| device_path(device.number))
            }) {
                Some(path) => call.ok(&bus::object_path(&path)),
                None => call.fail(UNKNOWN_DEVICE, format!("no device {interface}")),
            },
            Err(reply) => reply,
        },
        (NM, "CheckConnectivity") => call.ok(&served.read(Model::connectivity)),
        (NM, "state") => call.ok(&served.read(Model::state)),
        _ => call.unknown(),
    }
}

async fn settings_call(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let hangs = served.read(|model| model.hangs_on_saved);
    if hangs && matches!(call.member.as_str(), "ListConnections" | "GetSettings") {
        std::future::pending::<()>().await;
    }
    match (call.interface.as_str(), call.member.as_str()) {
        (SETTINGS, "ListConnections") => call.ok(&served.read(|model| {
            model
                .connections
                .iter()
                .map(|saved| bus::object_path(&saved_path(saved.number)))
                .collect::<Vec<_>>()
        })),
        (SETTINGS, "GetConnectionByUuid") => match call.args::<(String,)>() {
            Ok((wanted,)) => match served.read(|model| {
                model
                    .connections
                    .iter()
                    .find(|saved| saved.uuid == wanted)
                    .map(|saved| saved_path(saved.number))
            }) {
                Some(path) => call.ok(&bus::object_path(&path)),
                None => call.fail(UNKNOWN_CONNECTION, format!("no connection {wanted}")),
            },
            Err(reply) => reply,
        },
        (CONNECTION, "GetSettings") => {
            let found = served.read(|model| {
                let number = number(&call.path, SETTINGS_PATH)?;
                model.connection(number).map(|saved| settings(saved, model))
            });
            match found {
                Some(settings) => call.ok(&settings),
                None => call.fail(UNKNOWN_CONNECTION, "no such connection"),
            }
        }
        (CONNECTION, "Save") => {
            served.read(|model| model.record(ClientCall::Save(call.path.clone())));
            let saved = served
                .change(|model| {
                    let connection = model.connection_mut(number(&call.path, SETTINGS_PATH)?)?;
                    connection.unsaved = false;
                    Some(())
                })
                .await;
            match saved {
                Some(()) => call.done(),
                None => call.fail(UNKNOWN_CONNECTION, "no such connection"),
            }
        }
        (CONNECTION, "Update2") => update2(served, call).await,
        (CONNECTION, "Delete") => {
            served.read(|model| model.record(ClientCall::Delete(call.path.clone())));
            let Some(connection) = number(&call.path, SETTINGS_PATH) else {
                return call.fail(UNKNOWN_CONNECTION, "no such connection");
            };
            served.emit(&call.path, CONNECTION, "Removed", &()).await;
            let signals = served.change(|model| model.delete(connection)).await;
            announce(served, signals).await;
            call.done()
        }
        _ => call.unknown(),
    }
}

/// `Update2`: replaces the profile's settings with the call's. Secrets the call leaves out stay,
/// as NetworkManager keeps them; only `autoconnect` is a setting the fake keeps.
async fn update2(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let (incoming, flags, _args) = match call.args::<(
        HashMap<String, HashMap<String, OwnedVariant>>,
        u32,
        HashMap<String, OwnedVariant>,
    )>() {
        Ok(args) => args,
        Err(reply) => return reply,
    };
    let incoming: HashMap<String, HashMap<String, Variant<'static>>> = incoming
        .into_iter()
        .map(|(setting, entries)| {
            let entries = entries
                .into_iter()
                .map(|(key, value)| (key, Variant::from(value)))
                .collect();
            (setting, entries)
        })
        .collect();
    let updated = served
        .change(|model| {
            let number = number(&call.path, SETTINGS_PATH)?;
            let current = settings(model.connection(number)?, model);
            let mut changed = Vec::new();
            for (setting, entries) in &incoming {
                for (key, value) in entries {
                    let same = current
                        .get(setting.as_str())
                        .and_then(|entries| entries.get(key.as_str()))
                        .is_some_and(|known| known == value);
                    if !same {
                        changed.push(format!("{setting}.{key}"));
                    }
                }
            }
            let mut dropped = Vec::new();
            for (setting, entries) in &current {
                for key in entries.keys() {
                    if !incoming
                        .get(*setting)
                        .is_some_and(|entries| entries.contains_key(*key))
                    {
                        dropped.push(format!("{setting}.{key}"));
                    }
                }
            }
            changed.sort();
            dropped.sort();
            model.record(ClientCall::Update2 {
                path: call.path.clone(),
                flags,
                changed,
                dropped,
            });
            let autoconnect = incoming
                .get("connection")
                .and_then(|entries| entries.get("autoconnect"))
                .map_or(Some(true), |value| bool::try_from(value).ok())?;
            model.connection_mut(number)?.autoconnect = autoconnect;
            Some(())
        })
        .await;
    match updated {
        Some(()) => {
            served.emit(&call.path, CONNECTION, "Updated", &()).await;
            call.ok(&HashMap::<String, OwnedVariant>::new())
        }
        None => call.fail(UNKNOWN_CONNECTION, "no such connection"),
    }
}

/// The secret agent registering and leaving; NetworkManager calls it back by the unique name of
/// the connection that registered.
async fn agent_manager_call(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let sender = call.sender().unwrap_or_default();
    match call.member.as_str() {
        "RegisterWithCapabilities" => match call.args::<(String, u32)>() {
            Ok((identifier, capabilities)) => {
                let valid = identifier.len() >= 3;
                if valid {
                    served.change(|model| model.agent = Some(sender)).await;
                }
                served.read(|model| {
                    model.record(ClientCall::RegisterAgent {
                        identifier: identifier.clone(),
                        capabilities,
                    });
                });
                if valid {
                    call.done()
                } else {
                    call.fail(
                        INVALID_ARGS,
                        format!("{identifier:?} isn't a valid identifier"),
                    )
                }
            }
            Err(reply) => reply,
        },
        "Unregister" => {
            let registered = served.read(|model| model.agent.as_deref() == Some(sender.as_str()));
            if registered {
                served.change(|model| model.agent = None).await;
            }
            // recorded last: a test that hears it finds the agent gone
            served.read(|model| model.record(ClientCall::UnregisterAgent));
            if registered {
                call.done()
            } else {
                call.fail(NOT_REGISTERED, "no agent is registered for this connection")
            }
        }
        _ => call.unknown(),
    }
}

async fn device_call(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    match (call.interface.as_str(), call.member.as_str()) {
        (DEVICE, "Disconnect") => {
            served.read(|model| model.record(ClientCall::Disconnect(call.path.clone())));
            let active = served.read(|model| model.device_by_path(&call.path)?.active);
            match active {
                Some(active) => {
                    tokio::spawn(deactivate(Arc::clone(served), active));
                    call.done()
                }
                None => call.fail(DEVICE_NOT_ACTIVE, "this device is not active"),
            }
        }
        (WIRELESS, "RequestScan") => {
            served.read(|model| model.record(ClientCall::RequestScan(call.path.clone())));
            if served.read(|model| model.hangs_on_scan) {
                std::future::pending::<()>().await;
            }
            let device = served.read(|model| {
                let device = model.device_by_path(&call.path)?;
                model.wireless_enabled.then(|| device.interface.clone())
            });
            match device {
                Some(device) => {
                    tokio::spawn(scan(Arc::clone(served), device));
                    call.done()
                }
                None => call.fail(NOT_ALLOWED, "scanning not allowed while unavailable"),
            }
        }
        (WIRELESS, "GetAccessPoints" | "GetAllAccessPoints") => call.ok(&served.read(|model| {
            model
                .device_by_path(&call.path)
                .map(|device| {
                    model
                        .visible_access_points(&device.interface)
                        .map(|access_point| {
                            bus::object_path(&access_point_path(access_point.number))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })),
        _ => call.unknown(),
    }
}

async fn announce(served: &Served<Model>, signals: Vec<Signal>) {
    for signal in signals {
        match signal {
            Signal::DeviceAdded(path) => {
                served
                    .emit(NM_PATH, NM, "DeviceAdded", &(bus::object_path(&path),))
                    .await;
            }
            Signal::DeviceRemoved(path) => {
                served
                    .emit(NM_PATH, NM, "DeviceRemoved", &(bus::object_path(&path),))
                    .await;
            }
            Signal::AccessPointAdded {
                device,
                access_point,
            } => {
                let body = (bus::object_path(&access_point),);
                served
                    .emit(&device, WIRELESS, "AccessPointAdded", &body)
                    .await;
            }
            Signal::NewConnection(path) => {
                let body = (bus::object_path(&path),);
                served
                    .emit(SETTINGS_PATH, SETTINGS, "NewConnection", &body)
                    .await;
            }
            Signal::ConnectionRemoved(path) => {
                let body = (bus::object_path(&path),);
                served
                    .emit(SETTINGS_PATH, SETTINGS, "ConnectionRemoved", &body)
                    .await;
            }
        }
    }
}

/// What NetworkManager announces of a new activation, once the call that made it is answered: the
/// reply carries the paths, the objects are listed a moment after.
async fn announce_after_reply(served: Arc<Served<Model>>, signals: Vec<Signal>) {
    served.change(|_| ()).await;
    announce(&served, signals).await;
}

/// The device an argument names, `None` for `/`.
fn device_argument(model: &Model, path: &OwnedObjectPath) -> Result<Option<String>, Refusal> {
    if path.as_str() == "/" {
        return Ok(None);
    }
    model
        .device_by_path(path.as_str())
        .map(|device| Some(device.interface.clone()))
        .ok_or_else(|| Refusal(UNKNOWN_DEVICE, format!("no device {}", path.as_str())))
}

async fn activate(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let (connection, device, specific) =
        match call.args::<(OwnedObjectPath, OwnedObjectPath, OwnedObjectPath)>() {
            Ok(args) => args,
            Err(reply) => return reply,
        };
    served.read(|model| {
        model.record(ClientCall::Activate {
            connection: connection.to_string(),
            device: device.to_string(),
            specific_object: specific.to_string(),
        });
    });
    if served.read(|model| model.hangs_on_activate) {
        std::future::pending::<()>().await;
    }
    let Some(connection) = number(connection.as_str(), SETTINGS_PATH) else {
        return call.fail(UNKNOWN_CONNECTION, "no such connection");
    };
    let access_point = number(specific.as_str(), &format!("{NM_PATH}/AccessPoint"));
    let begun = served
        .change_unannounced(|model| {
            let device = device_argument(model, &device)?;
            model.begin(connection, device, access_point)
        })
        .await;
    match begun {
        Ok((active, signals)) => {
            tokio::spawn(progress(Arc::clone(served), active));
            call.ok(&bus::object_path(&active_path(active)))
                .then(announce_after_reply(Arc::clone(served), signals))
        }
        Err(Refusal(name, message)) => call.fail(name, message),
    }
}

async fn add_and_activate(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    type Settings = HashMap<String, HashMap<String, OwnedVariant>>;
    let (mut settings, device, specific, options) = match call.args::<(
        Settings,
        OwnedObjectPath,
        OwnedObjectPath,
        HashMap<String, OwnedVariant>,
    )>() {
        Ok(args) => args,
        Err(reply) => return reply,
    };
    let unsaved = options
        .get("persist")
        .and_then(|persist| String::try_from(persist.clone()).ok())
        .is_some_and(|persist| persist != "disk");
    let ssid = settings
        .get_mut("802-11-wireless")
        .and_then(|wireless| wireless.remove("ssid"))
        .and_then(|ssid| Vec::<u8>::try_from(ssid).ok())
        .map(|ssid| String::from_utf8_lossy(&ssid).into_owned());
    let mut security = settings
        .remove("802-11-wireless-security")
        .unwrap_or_default();
    let text = |value: Option<OwnedVariant>| value.and_then(|value| String::try_from(value).ok());
    let key_management = text(security.remove("key-mgmt"));
    let password = text(security.remove("psk"));
    served.read(|model| {
        model.record(ClientCall::AddAndActivate {
            ssid: ssid.clone().map(String::into_bytes).unwrap_or_default(),
            key_management,
            psk: password.clone(),
            persist: text(options.get("persist").cloned()),
            device: device.to_string(),
            specific_object: specific.to_string(),
        });
    });
    let Some(ssid) = ssid else {
        return call.fail(INVALID_ARGS, "only Wi-Fi connections are added here");
    };
    let access_point = number(specific.as_str(), &format!("{NM_PATH}/AccessPoint"));
    let begun = served
        .change_unannounced(|model| {
            let device = device_argument(model, &device)?;
            let (connection, added) = model.add_wifi(ssid, password);
            if let Some(saved) = model.connection_mut(connection) {
                saved.unsaved = unsaved;
            }
            match model.begin(connection, device, access_point) {
                Ok((active, mut signals)) => {
                    signals.insert(0, added);
                    Ok((connection, active, signals))
                }
                Err(refusal) => {
                    model.connections.retain(|saved| saved.number != connection);
                    Err(refusal)
                }
            }
        })
        .await;
    match begun {
        Ok((connection, active, signals)) => {
            tokio::spawn(progress(Arc::clone(served), active));
            call.ok(&(
                bus::object_path(&saved_path(connection)),
                bus::object_path(&active_path(active)),
                HashMap::<String, OwnedVariant>::new(),
            ))
            .then(announce_after_reply(Arc::clone(served), signals))
        }
        Err(Refusal(name, message)) => call.fail(name, message),
    }
}

/// Steps an activation through the device's states, and fails it at the end for want of the
/// right password.
async fn progress(served: Arc<Served<Model>>, active: u32) {
    sleep(STEP).await;
    if !served.change(|model| model.step(active, CONFIG)).await {
        return;
    }
    sleep(STEP).await;
    let fails = served.read(|model| model.active(active).is_some_and(|entry| entry.fails));
    if !fails && !served.change(|model| model.step(active, IP_CONFIG)).await {
        return;
    }
    sleep(STEP).await;
    if served.change(|model| model.finish(active)).await {
        return;
    }
    match secrets(&served, active).await {
        Secrets::Given => {
            if served.change(|model| model.step(active, IP_CONFIG)).await {
                sleep(STEP).await;
                served.change(|model| model.finish(active)).await;
            }
            return;
        }
        Secrets::Gone => return,
        Secrets::Refused => {}
    }
    served.change(|model| model.fail(active)).await;
    sleep(STEP).await;
    let signals = served.change(|model| model.drop_active(active)).await;
    announce(&served, signals).await;
}

/// How asking the secret agent for an activation ended.
#[derive(Debug, PartialEq, Eq)]
enum Secrets {
    /// The agent gave the right password: the activation goes on.
    Given,
    /// There is no agent, it refused, or it took too long: the activation fails for want of one.
    Refused,
    /// The activation was taken down while it waited.
    Gone,
}

/// Asks the registered agent for the secrets `active` lacks, again with `REQUEST_NEW` while what
/// it gives is wrong, as NetworkManager does; `CancelGetSecrets` when the activation is taken
/// down or the agent takes too long. Without an agent NetworkManager waits a while, then fails.
async fn secrets(served: &Arc<Served<Model>>, active: u32) -> Secrets {
    loop {
        let Some(agent) = served.read(|model| model.agent.clone()) else {
            sleep(STEP * 4).await;
            return Secrets::Refused;
        };
        let Some(ask) = served.read(|model| model.secret_ask(active)) else {
            return Secrets::Gone;
        };
        let limit = served.read(|model| model.secrets_timeout);
        let body = (
            &ask.settings,
            bus::object_path(&ask.path),
            ask.setting,
            &ask.hints,
            ask.flags,
        );
        let call = served.connection().call_method(
            Some(agent.as_str()),
            AGENT_PATH,
            Some(AGENT),
            "GetSecrets",
            &body,
        );
        let reply = tokio::select! {
            reply = call => reply,
            () = taken_down(served, active) => {
                cancel_get_secrets(served, &agent, &ask).await;
                return Secrets::Gone;
            }
            () = sleep(limit) => {
                cancel_get_secrets(served, &agent, &ask).await;
                return Secrets::Refused;
            }
        };
        let given = reply.ok().and_then(|reply| {
            let mut body: HashMap<String, HashMap<String, OwnedVariant>> =
                reply.body().deserialize().ok()?;
            let setting = body.remove(ask.setting)?;
            if ask.setting == "wireguard" {
                return Some(Given::WireGuard(setting));
            }
            let secret = setting.get(ask.hints.first()?.as_str())?.clone();
            String::try_from(secret).ok().map(Given::Password)
        });
        let Some(given) = given else {
            return Secrets::Refused;
        };
        if served.change(|model| model.give(active, given)).await {
            return Secrets::Given;
        }
    }
}

/// Returns once `active` isn't waiting for its connection to come up.
async fn taken_down(served: &Served<Model>, active: u32) {
    while served.read(|model| {
        model
            .active(active)
            .is_some_and(|entry| entry.state == ACTIVE_ACTIVATING)
    }) {
        sleep(WATCH).await;
    }
}

async fn cancel_get_secrets(served: &Served<Model>, agent: &str, ask: &Ask) {
    let cancelled = served
        .connection()
        .call_method(
            Some(agent),
            AGENT_PATH,
            Some(AGENT),
            "CancelGetSecrets",
            &(bus::object_path(&ask.path), ask.setting),
        )
        .await;
    if let Err(error) = cancelled {
        debug!(%error, "the secret agent refused a cancel");
    }
}

async fn deactivate(served: Arc<Served<Model>>, active: u32) {
    if !served.change(|model| model.deactivating(active)).await {
        return;
    }
    sleep(STEP).await;
    let signals = served.change(|model| model.drop_active(active)).await;
    announce(&served, signals).await;
}

async fn scan(served: Arc<Served<Model>>, device: String) {
    sleep(served.read(|model| model.scan_time)).await;
    let signals = served.change(|model| model.scanned(&device)).await;
    announce(&served, signals).await;
}

async fn set(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let (interface, name, value) = match call.args::<(String, String, OwnedVariant)>() {
        Ok(args) => args,
        Err(reply) => return reply,
    };
    if call.path != NM_PATH || interface != NM || name != "WirelessEnabled" {
        return call.fail(READ_ONLY, format!("{name} can't be set here"));
    }
    let Ok(enabled) = bool::try_from(value) else {
        return call.fail(INVALID_ARGS, "WirelessEnabled is a boolean");
    };
    let slow = served.read(|model| {
        model.record(ClientCall::SetWirelessEnabled(enabled));
        model.slow_wireless_enabled
    });
    sleep(slow).await;
    let signals = served.change(|model| model.set_wireless(enabled)).await;
    announce(served, signals).await;
    if enabled {
        autoconnect(served).await;
    }
    call.done()
}

/// Begins the saved connections that connect on their own.
async fn autoconnect(served: &Arc<Served<Model>>) {
    let wanted = served.read(Model::autoconnect);
    for (connection, device) in wanted {
        let begun = served
            .change(|model| model.begin(connection, Some(device), None))
            .await;
        if let Ok((active, signals)) = begun {
            announce(served, signals).await;
            tokio::spawn(progress(Arc::clone(served), active));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laptop() -> Model {
        let scenario: Scenario = toml::from_str(
            r#"
            [[device]]
            interface = "lo"
            kind = "loopback"
            [[device]]
            interface = "eth0"
            kind = "ethernet"
            cable = false
            [[device]]
            interface = "wlan0"
            kind = "wifi"
            ipv4 = ["192.168.1.20/24"]
            ipv6 = ["2001:db8::20/64"]
            [[access-point]]
            ssid = "home"
            device = "wlan0"
            strength = 70
            security = "wpa2"
            password = "secret"
            [[access-point]]
            ssid = "later"
            device = "wlan0"
            strength = 40
            after-scan = true
            [[connection]]
            id = "home"
            kind = "wifi"
            password = "secret"
            active = true
            [[connection]]
            id = "work"
            kind = "vpn"
            active = true
            [[connection]]
            id = "tunnel"
            kind = "wireguard"
            ipv4 = ["10.8.0.2/24"]
            "#,
        )
        .unwrap();
        Model::new(scenario).unwrap()
    }

    fn device_state(model: &Model, interface: &str) -> u32 {
        model.device(interface).unwrap().state
    }

    #[test]
    fn the_scenario_starts_connected_with_the_vpn_on_wifi() {
        let model = laptop();
        assert_eq!(model.state(), 70);
        assert_eq!(model.connectivity(), 4);
        assert_eq!(device_state(&model, "wlan0"), ACTIVATED);
        assert_eq!(device_state(&model, "eth0"), UNAVAILABLE);
        let vpn = model
            .active
            .iter()
            .find(|active| model.kind_of(active) == Some(ConnectionKind::Vpn))
            .unwrap();
        assert_eq!(vpn.device, "wlan0");
        let primary = model.primary().unwrap();
        assert_eq!(model.kind_of(primary), Some(ConnectionKind::Wifi));
    }

    #[test]
    fn a_reset_puts_the_activations_and_the_wifi_switch_back_to_the_scenarios() {
        let mut model = laptop();
        let tunnel = model
            .connections
            .iter()
            .find(|saved| saved.id == "tunnel")
            .unwrap()
            .number;
        let (active, _) = model.begin(tunnel, None, None).unwrap();
        assert!(model.finish(active));
        model.set_wireless(false);
        assert_eq!(device_state(&model, "wlan0"), UNAVAILABLE);

        let signals = model.reset().unwrap();
        assert!(
            signals
                .iter()
                .any(|s| matches!(s, Signal::DeviceRemoved(_)))
        );
        assert!(model.device("wg0").is_none());
        assert_eq!(device_state(&model, "wlan0"), ACTIVATED);
        let up: Vec<&str> = model
            .active
            .iter()
            .filter_map(|active| model.connection(active.connection))
            .map(|saved| saved.id.as_str())
            .filter(|id| *id != "lo")
            .collect();
        assert_eq!(up, ["home", "work"]);
    }

    #[test]
    fn wireguard_brings_its_device_and_takes_it_away() {
        let mut model = laptop();
        let tunnel = model
            .connections
            .iter()
            .find(|saved| saved.id == "tunnel")
            .unwrap()
            .number;
        let (active, signals) = model.begin(tunnel, None, None).unwrap();
        assert!(matches!(signals.as_slice(), [Signal::DeviceAdded(_)]));
        assert!(model.finish(active));
        assert_eq!(device_state(&model, "wg0"), ACTIVATED);
        let signals = model.drop_active(active);
        assert!(matches!(signals.as_slice(), [Signal::DeviceRemoved(_)]));
        assert!(model.device("wg0").is_none());
    }

    #[test]
    fn a_wrong_password_fails_and_the_device_ends_disconnected() {
        let mut model = laptop();
        let (connection, _) = model.add_wifi("home".into(), Some("wrong".into()));
        let (active, _) = model.begin(connection, None, None).unwrap();
        assert!(!model.finish(active));
        assert_eq!(device_state(&model, "wlan0"), NEED_AUTH);
        model.fail(active);
        assert_eq!(device_state(&model, "wlan0"), FAILED);
        model.drop_active(active);
        assert_eq!(device_state(&model, "wlan0"), DISCONNECTED);
        assert_eq!(model.state(), 20);
    }

    #[test]
    fn a_connection_without_its_secret_asks_the_agent_and_a_wrong_one_again() {
        let mut model = laptop();
        let (connection, _) = model.add_wifi("home".into(), None);
        let (active, _) = model.begin(connection, None, None).unwrap();
        assert!(!model.finish(active));
        let ask = model.secret_ask(active).unwrap();
        assert_eq!(
            (ask.setting, ask.hints.as_slice()),
            ("802-11-wireless-security", ["psk".to_owned()].as_slice())
        );
        assert_eq!(ask.flags, ALLOW_INTERACTION);

        assert!(!model.give(active, "wrong".into()));
        let again = model.secret_ask(active).unwrap();
        assert_eq!(again.flags, ALLOW_INTERACTION | REQUEST_NEW);
        assert!(model.give(active, "secret".into()));
        assert!(model.finish(active));
        assert_eq!(device_state(&model, "wlan0"), ACTIVATED);
    }

    #[test]
    fn a_saved_password_that_fails_is_asked_again_as_new() {
        let mut model = laptop();
        let (connection, _) = model.add_wifi("home".into(), Some("wrong".into()));
        let (active, _) = model.begin(connection, None, None).unwrap();
        assert!(!model.finish(active));
        assert_eq!(
            model.secret_ask(active).unwrap().flags,
            ALLOW_INTERACTION | REQUEST_NEW
        );
        model.drop_active(active);
        assert!(model.secret_ask(active).is_none());
    }

    #[test]
    fn an_enterprise_network_asks_for_the_password_of_its_802_1x_setting() {
        let scenario: Scenario = toml::from_str(
            r#"
            [[device]]
            interface = "wlan0"
            kind = "wifi"
            [[access-point]]
            ssid = "campus"
            device = "wlan0"
            strength = 70
            security = "enterprise"
            [[connection]]
            id = "campus"
            kind = "wifi"
            autoconnect = false
            "#,
        )
        .unwrap();
        let mut model = Model::new(scenario).unwrap();
        let connection = model.connections[0].number;
        let (active, _) = model.begin(connection, None, None).unwrap();
        assert!(!model.finish(active));
        let ask = model.secret_ask(active).unwrap();
        assert_eq!(
            (ask.setting, ask.hints.as_slice()),
            ("802-1x", ["password".to_owned()].as_slice())
        );
        assert!(ask.settings.contains_key("802-1x"));
        assert!(model.give(active, "anything".into()));
    }

    const PEER: &str = "aGVsbG8gd29ybGQgdGhpcyBpcyBub3QgYSByZWFsIGtleQ=";

    /// A model with a `WireGuard` connection that leaves its keys to the agent, and the
    /// activation that waits for them.
    fn waiting_wireguard() -> (Model, u32) {
        let scenario: Scenario = toml::from_str(&format!(
            r#"
            [[connection]]
            id = "wg-office"
            kind = "wireguard"
            interface = "wg1"
            autoconnect = false
            private-key = "the-private-key"
            peer = "{PEER}"
            preshared-key = "the-preshared-key"
            "#
        ))
        .unwrap();
        let mut model = Model::new(scenario).unwrap();
        let connection = model.connections[0].number;
        let (active, _) = model.begin(connection, None, None).unwrap();
        assert!(!model.finish(active));
        (model, active)
    }

    fn peers(entries: &[(&str, &str)]) -> OwnedVariant {
        let peers: Vec<HashMap<String, Variant<'static>>> = entries
            .iter()
            .map(|(public_key, preshared_key)| {
                HashMap::from([
                    (
                        "public-key".to_owned(),
                        Variant::from((*public_key).to_owned()),
                    ),
                    (
                        "preshared-key".to_owned(),
                        Variant::from((*preshared_key).to_owned()),
                    ),
                ])
            })
            .collect();
        OwnedVariant::try_from(Variant::from(peers)).unwrap()
    }

    fn reply(private_key: &str, peers: OwnedVariant) -> Given {
        Given::WireGuard(HashMap::from([
            (
                "private-key".to_owned(),
                OwnedVariant::try_from(Variant::from(private_key.to_owned())).unwrap(),
            ),
            ("peers".to_owned(), peers),
        ]))
    }

    #[test]
    fn a_wireguard_connection_asks_for_its_keys_and_takes_the_right_ones() {
        let (mut model, active) = waiting_wireguard();
        let ask = model.secret_ask(active).unwrap();
        assert_eq!(ask.setting, "wireguard");
        assert_eq!(
            ask.hints,
            [
                "private-key".to_owned(),
                format!("peers.{PEER}.preshared-key")
            ]
        );
        assert_eq!(ask.flags, ALLOW_INTERACTION);
        assert!(ask.settings["wireguard"].contains_key("peers"));

        assert!(model.give(
            active,
            reply("the-private-key", peers(&[(PEER, "the-preshared-key")]))
        ));
        assert!(model.finish(active));
        assert_eq!(device_state(&model, "wg1"), ACTIVATED);
    }

    #[test]
    fn a_wrong_wireguard_key_is_asked_again_as_new() {
        let (mut model, active) = waiting_wireguard();
        for wrong in [
            reply("wrong", peers(&[(PEER, "the-preshared-key")])),
            reply("the-private-key", peers(&[(PEER, "wrong")])),
            reply(
                "the-private-key",
                peers(&[("another", "the-preshared-key")]),
            ),
            reply("the-private-key", peers(&[])),
        ] {
            assert!(!model.give(active, wrong));
            assert_eq!(
                model.secret_ask(active).unwrap().flags,
                ALLOW_INTERACTION | REQUEST_NEW
            );
        }
    }

    #[test]
    fn peers_that_are_not_an_array_of_dictionaries_are_refused() {
        let (mut model, active) = waiting_wireguard();
        let text = OwnedVariant::try_from(Variant::from("the-preshared-key")).unwrap();
        assert!(!model.give(active, reply("the-private-key", text)));
        assert!(!model.finish(active));
    }

    #[test]
    fn a_failed_device_names_no_secrets_as_the_reason() {
        assert_eq!(state_reason(FAILED, NO_SECRETS), NO_SECRETS);
        assert_eq!(state_reason(FAILED, 53), 53);
        assert_eq!(state_reason(ACTIVATED, NO_SECRETS), 0);
    }

    #[test]
    fn switching_wifi_off_takes_its_connections_and_the_vpn_down() {
        let mut model = laptop();
        model.set_wireless(false);
        assert_eq!(device_state(&model, "wlan0"), UNAVAILABLE);
        assert!(
            model
                .active
                .iter()
                .all(|active| model.kind_of(active) == Some(ConnectionKind::Loopback))
        );
        assert_eq!(model.visible_access_points("wlan0").count(), 0);
        model.set_wireless(true);
        assert_eq!(model.autoconnect().len(), 1);
    }

    #[test]
    fn a_scan_finds_what_was_kept_for_it() {
        let mut model = laptop();
        assert_eq!(model.visible_access_points("wlan0").count(), 1);
        let signals = model.scanned("wlan0");
        assert!(matches!(
            signals.as_slice(),
            [Signal::AccessPointAdded { .. }]
        ));
        assert_eq!(model.visible_access_points("wlan0").count(), 2);
    }

    #[test]
    fn deleting_an_active_connection_takes_it_down() {
        let mut model = laptop();
        let home = model
            .connections
            .iter()
            .find(|saved| saved.id == "home")
            .unwrap()
            .number;
        model.delete(home);
        assert_eq!(device_state(&model, "wlan0"), DISCONNECTED);
        assert!(model.connection(home).is_none());
    }

    #[test]
    fn the_default_scenario_starts_with_wifi_vpn_and_wireguard_up() {
        let laptop = crate::load(None).unwrap();
        let model = Model::new(laptop.network.unwrap()).unwrap();
        let mut up: Vec<ConnectionKind> = model
            .active
            .iter()
            .filter(|active| active.state == ACTIVE_ACTIVATED)
            .filter_map(|active| model.kind_of(active))
            .collect();
        up.sort_by_key(|kind| kind.nm());
        assert_eq!(
            up,
            [
                ConnectionKind::Wifi,
                ConnectionKind::Loopback,
                ConnectionKind::Vpn,
                ConnectionKind::WireGuard
            ]
        );
    }

    #[test]
    fn a_profile_in_memory_shows_unsaved_until_it_is_saved() {
        let mut model = laptop();
        let (connection, _) = model.add_wifi("office".into(), None);
        let saved = format!("{:?}", render(&model));
        model.connection_mut(connection).unwrap().unsaved = true;
        let unsaved = format!("{:?}", render(&model));
        assert_ne!(saved, unsaved);
        model.connection_mut(connection).unwrap().unsaved = false;
        assert_eq!(format!("{:?}", render(&model)), saved);
    }

    #[test]
    fn the_tree_has_every_object_the_service_reads() {
        let model = laptop();
        let tree = render(&model);
        let debug = format!("{tree:?}");
        for wanted in [
            IP4,
            IP6,
            ACCESS_POINT,
            ACTIVE,
            VPN,
            WIRELESS,
            WIRED,
            CONNECTION,
        ] {
            assert!(debug.contains(wanted), "{wanted}");
        }
    }
}
