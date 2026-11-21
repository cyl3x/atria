//! The network service on the actor runtime, against the shared fake NetworkManager
//! (atria-headless-fakes) on a private `dbus-daemon` that plays the system bus: the state it
//! publishes, how it follows NetworkManager's signals, what its actions ask of NetworkManager,
//! what it does only while the windows read, ask or place it, and NetworkManager going away and
//! coming back. No test reaches the real NetworkManager.
//!
//! Real time, except for the end of the demand test: the bus is another process, and a paused
//! clock would run out the service's read timeouts while the bus answers. That test pauses the
//! clock once nothing is demanded and no read is left. Each test runs on a `LocalSet`, where
//! actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::future::poll_fn;
use std::io::{self};
use std::net::IpAddr;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use atria_core::actor::{Demand, DemandOf, SnapshotOf};
use atria_core::definition::{AttemptKey, AttemptValue};
use atria_core::{Availability, Secret, UnavailableReason};
use atria_headless_fakes::network::{self as fake, Answered, ClientCall as Call, NetworkManager};
use atria_network::{
    AccessPoint, ActiveConnection, ActiveState, Address, AnswerSecretRequest, Backends, Band,
    CancelSecretRequest, ConnectAccessPoint, ConnectionKind, ConnectionRef, ConnectionUuid,
    Connectivity, Device, DeviceKind, DeviceState, DisconnectDevice, Forget, GlobalState,
    InterfaceName, Network, NetworkConfig, NetworkFailureReason, NetworkSecretAgent, NetworkState,
    NetworkView, Primary, Rescan, SavedConnection, SecretReason, Security, SetActive,
    SetAutoconnect, SetNetworkingEnabled, SetWirelessEnabled, Traffic,
};
use atria_test_support::{PrivateBus, until};
use inotify::{Inotify, WatchMask};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::timeout;
use zbus::message::Type;
use zbus::{Connection, MessageStream, ObjectPath, OwnedVariant};

const AGENT_PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";
const AGENT: &str = "org.freedesktop.NetworkManager.SecretAgent";
const AGENT_ERROR: &str = "org.freedesktop.NetworkManager.SecretAgent";

/// The numbers of the first objects of every scenario here: the devices come first.
const WIFI: &str = "/org/freedesktop/NetworkManager/Devices/3";

/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long something that shouldn't happen is waited for.
const QUIET: Duration = Duration::from_millis(300);
const A_DAY: Duration = Duration::from_hours(24);

/// Loopback, a wired device without a cable, and Wi-Fi connected to `home` on 5 GHz, with the same
/// network on 2.4 GHz, an open cafe, and a hidden network in range; `home` and a VPN saved.
const LAPTOP: &str = r#"
[[device]]
interface = "lo"
kind = "loopback"
[[device]]
interface = "enp3s0"
kind = "ethernet"
cable = false
[[device]]
interface = "wlan0"
kind = "wifi"
ipv4 = ["192.168.1.20/24"]
ipv6 = ["fe80::1/64", "2001:db8::20/64"]

[[access-point]]
ssid = "home"
device = "wlan0"
strength = 40
frequency = 5180
security = "wpa2"
[[access-point]]
ssid = "home"
device = "wlan0"
strength = 90
frequency = 2412
security = "wpa2"
[[access-point]]
ssid = "cafe"
device = "wlan0"
strength = 60
frequency = 2437
[[access-point]]
ssid = ""
device = "wlan0"
strength = 99
frequency = 2462
security = "wpa2"

[[connection]]
id = "home"
uuid = "uuid-home"
kind = "wifi"
password = "secret"
active = true
frequency = 5180
[[connection]]
id = "work"
uuid = "uuid-work"
kind = "vpn"
autoconnect = false
"#;

/// An access point of the Wi-Fi device, as a scenario's text.
fn access_point(ssid: &str, strength: u8, frequency: u32, security: &str, extra: &str) -> String {
    format!(
        "[[access-point]]\nssid = {ssid:?}\ndevice = \"wlan0\"\nstrength = {strength}\n\
         frequency = {frequency}\nsecurity = {security:?}\n{extra}\n"
    )
}

fn laptop(extra: &str) -> String {
    format!("{LAPTOP}{extra}")
}

/// NetworkManager on the private bus: the shared fake, and the calls it received.
struct Fake {
    nm: NetworkManager,
    calls: mpsc::UnboundedReceiver<Call>,
}

impl Deref for Fake {
    type Target = NetworkManager;

    fn deref(&self) -> &NetworkManager {
        &self.nm
    }
}

impl Fake {
    async fn start(bus: &PrivateBus, scenario: &str) -> Self {
        let (nm, calls) = NetworkManager::start(&bus.address, scenario).await.unwrap();
        Self { nm, calls }
    }

    async fn next_call(&mut self) -> Call {
        timeout(PATIENCE, self.calls.recv())
            .await
            .expect("no call came")
            .unwrap()
    }

    async fn assert_no_call(&mut self) {
        if let Ok(call) = timeout(QUIET, self.calls.recv()).await {
            panic!("an unexpected call: {call:?}");
        }
    }

    /// The path of an object the fake creates as a call is handled, once it exists.
    async fn path_of(&self, lookup: impl Fn(&NetworkManager) -> Option<String>) -> String {
        timeout(PATIENCE, async {
            loop {
                if let Some(path) = lookup(&self.nm) {
                    return path;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the object never came")
    }

    /// Leaves the bus, as NetworkManager does when it stops.
    async fn stop(self) {
        self.nm.stop().await;
    }
}

/// `/proc/net/dev` with these interfaces' received and sent bytes.
fn write_counters(file: &Path, counters: &[(&str, u64, u64)]) {
    let mut text = String::from(
        "Inter-|   Receive                                                |  Transmit\n \
         face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n",
    );
    for (interface, rx, tx) in counters {
        writeln!(
            text,
            "{interface:>6}: {rx} 0 0 0 0 0 0 0 {tx} 0 0 0 0 0 0 0"
        )
        .unwrap();
    }
    fs::write(file, text).unwrap();
}

/// Counts `GetAll` calls on the bus: a monitor sees every call, in the bus's order.
struct Monitor {
    stream: MessageStream,
    /// Where the markers are sent from.
    probe: Connection,
    _connection: Connection,
}

impl Monitor {
    async fn start(address: &str) -> Self {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Monitoring"),
                "BecomeMonitor",
                &(vec!["type='method_call',member='GetAll'"], 0_u32),
            )
            .await
            .unwrap();
        let probe = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        Self {
            stream: MessageStream::from(&connection),
            probe,
            _connection: connection,
        }
    }

    /// The `GetAll` calls since the last count. A call to the bus itself, sent after them, comes
    /// after them in the monitor too, so waiting for it waits for all of them.
    async fn get_alls(&mut self) -> usize {
        use futures_core::Stream as _;

        drop(
            self.probe
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &("org.atria.Marker",),
                )
                .await,
        );
        let mut count = 0;
        timeout(PATIENCE, async {
            loop {
                let message =
                    poll_fn(
                        |context| match Pin::new(&mut self.stream).poll_next(context) {
                            Poll::Ready(message) => Poll::Ready(message),
                            Poll::Pending => Poll::Pending,
                        },
                    )
                    .await
                    .unwrap()
                    .unwrap();
                let to_bus = message
                    .header()
                    .destination()
                    .is_some_and(|destination| destination.as_str() == "org.freedesktop.DBus");
                if to_bus {
                    return;
                }
                // the bus's own signals and replies to the monitor reach it too
                if message.message_type() != Type::MethodCall {
                    continue;
                }
                count += 1;
            }
        })
        .await
        .expect("the monitor saw the marker");
        count
    }
}

type Running = atria_test_support::Running<Network>;

fn start(bus: &PrivateBus, counters: PathBuf) -> Running {
    Running::start(NetworkConfig::new(Backends {
        system_bus: bus.address.clone(),
        traffic: counters,
    }))
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// The state the service published last.
fn state(running: &Running) -> NetworkState {
    (*running.snapshot.borrow().value).clone()
}

fn availability(running: &Running) -> Availability {
    running.availability.borrow().clone()
}

fn interface(name: &str) -> InterfaceName {
    InterfaceName(name.into())
}

fn uuid(uuid: &str) -> ConnectionUuid {
    ConnectionUuid(uuid.into())
}

fn device<'a>(state: &'a NetworkState, name: &str) -> Option<&'a Device> {
    state
        .devices
        .iter()
        .find(|device| device.interface.0 == name)
}

/// What the windows do: read the access points, place the secret agent (in a dialog's `Logic`
/// window), and ask for the traffic of these devices.
fn wanting(access_points: bool, agent: bool, traffic: &[&str]) -> DemandOf<Network> {
    let mut demand = Demand::default();
    if access_points {
        demand = demand.read(NetworkView::ACCESS_POINTS);
    }
    if agent {
        demand = demand.place(NetworkSecretAgent);
    }
    traffic
        .iter()
        .fold(demand, |demand, device| demand.query(traffic_of(device)))
}

fn traffic_of(device: &str) -> Traffic {
    Traffic {
        device_id: device.into(),
    }
}

/// `connect-access-point(device-id, ssid, security, password)`, an empty password for none.
fn connect(device: &str, ssid: &str, security: Security, password: &str) -> ConnectAccessPoint {
    ConnectAccessPoint {
        device_id: device.into(),
        ssid: ssid.into(),
        security,
        password: Secret::from(password),
    }
}

fn autoconnect(uuid: &str, autoconnect: bool) -> SetAutoconnect {
    SetAutoconnect {
        saved_connection_id: uuid.into(),
        autoconnect,
    }
}

fn activate(uuid: &str) -> SetActive {
    SetActive {
        saved_connection_id: uuid.into(),
        active: true,
    }
}

fn deactivate(uuid: &str) -> SetActive {
    SetActive {
        saved_connection_id: uuid.into(),
        active: false,
    }
}

fn forget(uuid: &str) -> Forget {
    Forget {
        saved_connection_id: uuid.into(),
    }
}

fn disconnect(device: &str) -> DisconnectDevice {
    DisconnectDevice {
        device_id: device.into(),
    }
}

fn answer(request: u64, values: Vec<Secret>) -> AnswerSecretRequest {
    AnswerSecretRequest {
        secret_request_id: request.to_string(),
        values,
    }
}

fn cancel(request: u64) -> CancelSecretRequest {
    CancelSecretRequest {
        secret_request_id: request.to_string(),
    }
}

fn counters_file(dir: &TempDir) -> PathBuf {
    let file = dir.path().join("dev");
    write_counters(&file, &[("lo", 0, 0), ("wlan0", 0, 0)]);
    file
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "the whole state, field by field")]
async fn the_state_is_published_before_the_service_is_available() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));

        running.reach(&Availability::Available).await;
        let home = AccessPoint {
            device: interface("wlan0"),
            ssid: "home".into(),
            strength: 40,
            security: Security::Personal,
            band: Band::FiveGhz,
            active: true,
            saved: true,
        };
        let address = |address: &str, prefix| Address {
            address: address.parse().unwrap(),
            prefix,
        };
        let shown = state(&running);
        assert_eq!(
            state(&running),
            NetworkState {
                state: GlobalState::ConnectedGlobal,
                connectivity: Connectivity::Full,
                networking_enabled: true,
                wireless_enabled: true,
                wireless_hardware_enabled: true,
                primary: Some(Primary {
                    id: "home".into(),
                    uuid: uuid("uuid-home"),
                    kind: ConnectionKind::Wifi,
                    interface: Some(interface("wlan0")),
                    access_point: Some(home.clone()),
                }),
                devices: vec![
                    Device {
                        interface: interface("enp3s0"),
                        kind: DeviceKind::Ethernet,
                        state: DeviceState::Unavailable,
                        ipv4: Vec::new(),
                        ipv6: Vec::new(),
                        hw_address: shown.devices[0].hw_address.clone(),
                        ipv4_gateway: None,
                        ipv6_gateway: None,
                        dns: Vec::new(),
                        connection: None,
                        access_point: None,
                        failure: None,
                        link_speed: None,
                    },
                    Device {
                        interface: interface("wlan0"),
                        kind: DeviceKind::Wifi,
                        state: DeviceState::Connected,
                        ipv4: vec![address("192.168.1.20", 24)],
                        ipv6: vec![address("fe80::1", 64), address("2001:db8::20", 64)],
                        hw_address: shown.devices[1].hw_address.clone(),
                        ipv4_gateway: Some("192.168.0.1".parse().unwrap()),
                        ipv6_gateway: Some("fe80::1".parse().unwrap()),
                        dns: vec!["192.168.0.1".parse().unwrap(), "fe80::1".parse().unwrap()],
                        connection: Some(ConnectionRef {
                            id: "home".into(),
                            uuid: uuid("uuid-home"),
                        }),
                        access_point: Some(home),
                        failure: None,
                        link_speed: None,
                    },
                ],
                active: vec![ActiveConnection {
                    id: "home".into(),
                    uuid: uuid("uuid-home"),
                    kind: ConnectionKind::Wifi,
                    state: ActiveState::Activated,
                    default_route: true,
                    external: false,
                    devices: vec![interface("wlan0")],
                }],
                connections: vec![
                    SavedConnection {
                        id: "home".into(),
                        uuid: uuid("uuid-home"),
                        kind: ConnectionKind::Wifi,
                        autoconnect: true,
                    },
                    SavedConnection {
                        id: "work".into(),
                        uuid: uuid("uuid-work"),
                        kind: ConnectionKind::Vpn,
                        autoconnect: false,
                    },
                ],
                access_points: Vec::new(),
                secret_requests: Vec::new(),
            }
        );
        // nothing is scanned for without demand
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn devices_added_and_removed_come_and_go() {
    local(async {
        let bus = PrivateBus::start();
        let tunnel = "[[connection]]\nid = \"tunnel\"\nkind = \"wireguard\"\nautoconnect = false\n";
        let fake = Fake::start(&bus, &laptop(tunnel)).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        // NetworkManager's signal, and the property change that comes with it
        fake.connect("tunnel").await.unwrap();
        let state = until(&mut running.snapshot, |state| {
            device(state, "wg0").is_some()
        })
        .await;
        assert_eq!(
            device(&state, "wg0").map(|device| (device.kind, device.state)),
            Some((DeviceKind::WireGuard, DeviceState::Connected))
        );

        fake.take_down("tunnel").await.unwrap();
        until(&mut running.snapshot, |state| {
            device(state, "wg0").is_none()
        })
        .await;
        assert_eq!(availability(&running), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_device_that_leaves_the_devices_property_alone_is_gone() {
    local(async {
        let bus = PrivateBus::start();
        let tunnel = "[[connection]]\nid = \"tunnel\"\nkind = \"wireguard\"\nautoconnect = false\n";
        let fake = Fake::start(&bus, &laptop(tunnel)).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        fake.connect("tunnel").await.unwrap();
        until(&mut running.snapshot, |state| {
            device(state, "wg0").is_some()
        })
        .await;

        // no DeviceRemoved: only the manager's property tells
        fake.take_down_without_device_removed("tunnel")
            .await
            .unwrap();
        until(&mut running.snapshot, |state| {
            device(state, "wg0").is_none()
        })
        .await;
        assert_eq!(availability(&running), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn changes_are_read_again_from_networkmanager() {
    local(async {
        let bus = PrivateBus::start();
        let fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        fake.set_ipv4("wlan0", &["10.0.0.7/8"]).await.unwrap();
        let state = until(&mut running.snapshot, |state| {
            device(state, "wlan0")
                .is_some_and(|wifi| wifi.ipv4.first().map(|ip| ip.prefix) == Some(8))
        })
        .await;
        assert_eq!(
            device(&state, "wlan0").unwrap().ipv4[0].address.to_string(),
            "10.0.0.7"
        );

        // the Wi-Fi drops: NetworkManager changes the device, the manager, and removes the
        // connection
        fake.take_down("home").await.unwrap();
        // the fake announces object by object: the manager's change comes before the device's
        let state = until(&mut running.snapshot, |state| {
            state.state == GlobalState::Disconnected
                && device(state, "wlan0").is_some_and(|wifi| {
                    wifi.state == DeviceState::Disconnected && wifi.access_point.is_none()
                })
        })
        .await;
        assert_eq!(state.connectivity, Connectivity::None);
        assert_eq!(state.primary, None);
        assert!(state.active.iter().all(|active| active.external));
        let wifi = device(&state, "wlan0").unwrap();
        assert_eq!(wifi.state, DeviceState::Disconnected);
        assert_eq!((wifi.ipv4.len(), wifi.ipv6.len()), (0, 0));
        assert_eq!(wifi.connection, None);
        assert_eq!(wifi.access_point, None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_failed_device_says_why_and_a_wired_one_its_link_speed() {
    local(async {
        let bus = PrivateBus::start();
        let wired = "[[connection]]\nid = \"wired\"\nkind = \"ethernet\"\nautoconnect = false\n";
        let scenario = laptop(wired).replace("cable = false", "cable = true");
        let fake = Fake::start(&bus, &scenario).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        fake.connect("wired").await.unwrap();
        let state = until(&mut running.snapshot, |state| {
            device(state, "enp3s0").is_some_and(|eth| eth.link_speed.is_some())
        })
        .await;
        let eth = device(&state, "enp3s0").unwrap();
        assert_eq!(eth.link_speed, Some(1000));

        // the Wi-Fi's secrets were refused
        fake.fail("home").await.unwrap();
        let state = until(&mut running.snapshot, |state| {
            device(state, "wlan0").is_some_and(|wifi| wifi.state == DeviceState::Failed)
        })
        .await;
        let wifi = device(&state, "wlan0").unwrap();
        assert_eq!(wifi.state, DeviceState::Failed);
        assert_eq!(wifi.link_speed, None);

        fake.take_down("home").await.unwrap();
        until(&mut running.snapshot, |state| {
            device(state, "wlan0").is_some_and(|wifi| wifi.state == DeviceState::Disconnected)
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn access_points_are_listed_and_scanned_for_only_on_demand() {
    local(async {
        let bus = PrivateBus::start();
        let guest = access_point("guest", 20, 2412, "open", "after-scan = true");
        let mut fake = Fake::start(&bus, &laptop(&guest)).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        fake.assert_no_call().await;

        running.mailbox.demand(wanting(true, false, &[]));
        assert_eq!(fake.next_call().await, Call::RequestScan(WIFI.into()));
        let state = until(&mut running.snapshot, |state| {
            !state.access_points.is_empty()
        })
        .await;
        let networks: Vec<_> = state
            .access_points
            .iter()
            .map(|network| {
                (
                    network.ssid.as_str(),
                    network.strength,
                    network.band,
                    network.security,
                    network.active,
                    network.saved,
                )
            })
            .collect();
        // home keeps the associated access point over the stronger one; the hidden one isn't listed
        assert_eq!(
            networks,
            [
                ("home", 40, Band::FiveGhz, Security::Personal, true, true),
                ("cafe", 60, Band::TwoGhz, Security::Open, false, false),
            ]
        );

        // the scan finds another network
        until(&mut running.snapshot, |state| {
            state
                .access_points
                .iter()
                .any(|network| network.ssid == "guest")
        })
        .await;

        // and the cafe's signal grows
        fake.set_strength("cafe", 2437, 85).await.unwrap();
        until(&mut running.snapshot, |state| {
            state
                .access_points
                .iter()
                .any(|network| network.ssid == "cafe" && network.strength == 85)
        })
        .await;

        running.mailbox.demand(wanting(false, false, &[]));
        let state = until(&mut running.snapshot, |state| {
            state.access_points.is_empty()
        })
        .await;
        // the associated access point stays on the device
        assert_eq!(
            device(&state, "wlan0")
                .and_then(|wifi| wifi.access_point.as_ref())
                .map(|home| home.ssid.as_str()),
            Some("home")
        );
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_access_points_strength_arrives_by_value_and_costs_no_read() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut monitor = Monitor::start(&bus.address).await;
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.demand(wanting(true, false, &[]));
        assert_eq!(fake.next_call().await, Call::RequestScan(WIFI.into()));
        until(&mut running.snapshot, |state| {
            !state.access_points.is_empty()
        })
        .await;
        monitor.get_alls().await;

        let strength = |state: &NetworkState, ssid: &str| {
            state
                .access_points
                .iter()
                .find(|network| network.ssid == ssid)
                .map(|network| network.strength)
        };
        fake.set_strength("cafe", 2437, 85).await.unwrap();
        until(&mut running.snapshot, |state| {
            strength(state, "cafe") == Some(85)
        })
        .await;
        assert_eq!(monitor.get_alls().await, 0);

        // not wanted: the access point isn't followed, and its signals wake nobody
        running.mailbox.demand(wanting(false, false, &[]));
        until(&mut running.snapshot, |state| {
            state.access_points.is_empty()
        })
        .await;
        monitor.get_alls().await;
        fake.set_strength("cafe", 2437, 10).await.unwrap();
        fake.set_connectivity(fake::Connectivity::Portal).await;
        until(&mut running.snapshot, |state| {
            state.connectivity == Connectivity::Portal
        })
        .await;
        assert_eq!(monitor.get_alls().await, 0);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn joining_a_saved_network_activates_its_connection() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running
            .mailbox
            .act(connect("wlan0", "home", Security::Personal, "ignored"));
        assert_eq!(
            fake.next_call().await,
            Call::Activate {
                connection: fake.saved_path("home").unwrap(),
                device: WIFI.into(),
                specific_object: "/".into(),
            }
        );
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

/// The office network, in range on two access points, and the campus one, which asks for a login.
fn office() -> String {
    [
        access_point("office", 30, 2412, "wpa2", ""),
        access_point("office", 70, 5500, "wpa2", ""),
        access_point("campus", 80, 2412, "enterprise", ""),
    ]
    .concat()
}

#[tokio::test]
async fn joining_a_new_network_adds_a_connection_for_its_strongest_access_point() {
    local(async {
        // a second join would replace the first activation, whose profile the service then deletes:
        // one fake each
        for (ssid, security, password, key_management, frequency) in [
            (
                "office",
                Security::Personal,
                Some("hunter2"),
                Some("wpa-psk"),
                5500,
            ),
            ("cafe", Security::Open, None, None, 2437),
        ] {
            let bus = PrivateBus::start();
            let mut fake = Fake::start(&bus, &laptop(&office())).await;
            let dir = TempDir::new().unwrap();
            let mut running = start(&bus, counters_file(&dir));
            running.reach(&Availability::Available).await;

            // nothing reads the access points: they are read for the action
            running.mailbox.act(connect(
                "wlan0",
                ssid,
                security,
                password.unwrap_or_default(),
            ));
            assert_eq!(
                fake.next_call().await,
                Call::AddAndActivate {
                    ssid: ssid.as_bytes().to_vec(),
                    key_management: key_management.map(Into::into),
                    psk: password.map(Into::into),
                    persist: Some("memory".into()),
                    device: WIFI.into(),
                    specific_object: fake.access_point_path(ssid, frequency).unwrap(),
                }
            );
            assert!(!format!("{:?}", state(&running)).contains("hunter2"));

            // an enterprise network, one out of range, and a device that isn't Wi-Fi are dropped
            for (device, ssid, security) in [
                ("wlan0", "campus", Security::Enterprise),
                ("wlan0", "elsewhere", Security::Personal),
                ("enp3s0", "cafe", Security::Open),
            ] {
                running
                    .mailbox
                    .act(connect(device, ssid, security, "secret"));
            }
            fake.assert_no_call().await;
            assert_eq!(availability(&running), Availability::Available);
            running.shutdown().await;
        }
    })
    .await;
}

/// A fake with the office network in range.
async fn joining_office(bus: &PrivateBus) -> Fake {
    Fake::start(bus, &laptop(&access_point("office", 70, 5500, "wpa2", ""))).await
}

fn join_office() -> ConnectAccessPoint {
    connect("wlan0", "office", Security::Personal, "hunter2")
}

#[tokio::test]
async fn a_new_network_is_saved_once_it_is_activated() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = joining_office(&bus).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(join_office());
        assert!(matches!(
            fake.next_call().await,
            Call::AddAndActivate { persist: Some(persist), .. } if persist == "memory"
        ));
        // still being set up: nothing is written
        fake.assert_no_call().await;
        // the fake takes 1.2 s to activate
        let saved = fake.path_of(|nm| nm.saved_path("office")).await;
        assert_eq!(fake.next_call().await, Call::Save(saved));
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_new_network_that_fails_to_activate_is_deleted_and_never_saved() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = joining_office(&bus).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(join_office());
        fake.next_call().await;
        let saved = fake.path_of(|nm| nm.saved_path("office")).await;
        // the service has the join, and sees the activation, before it fails
        until(&mut running.snapshot, |state| {
            state.active.iter().any(|active| active.id == "office")
        })
        .await;
        fake.fail("office").await.unwrap();
        assert_eq!(fake.next_call().await, Call::Delete(saved));
        fake.assert_no_call().await;

        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_new_network_whose_active_connection_vanishes_is_deleted() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = joining_office(&bus).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(join_office());
        fake.next_call().await;
        let saved = fake.path_of(|nm| nm.saved_path("office")).await;
        until(&mut running.snapshot, |state| {
            state.active.iter().any(|active| active.id == "office")
        })
        .await;
        // the end comes in the batch after the one that showed the activation
        fake.take_down("office").await.unwrap();
        assert_eq!(fake.next_call().await, Call::Delete(saved));
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_join_retried_with_another_password_makes_a_new_profile() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = joining_office(&bus).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        running.mailbox.demand(wanting(true, false, &[]));
        assert_eq!(fake.next_call().await, Call::RequestScan(WIFI.into()));

        running
            .mailbox
            .act(connect("wlan0", "office", Security::Personal, "hunter1"));
        assert!(matches!(
            fake.next_call().await,
            Call::AddAndActivate { .. }
        ));
        let first = fake.path_of(|nm| nm.saved_path("office")).await;
        // the join's profile is listed and its activation goes on: still, it isn't saved
        until(&mut running.snapshot, |state| {
            state.active.iter().any(|active| active.id == "office")
                && state.connections.iter().any(|saved| saved.id == "office")
        })
        .await;
        let office = |state: &NetworkState| {
            state
                .access_points
                .iter()
                .find(|network| network.ssid == "office")
                .map(|network| network.saved)
        };
        assert_eq!(office(&state(&running)), Some(false));

        // the user typed it again before the first activation ended
        running
            .mailbox
            .act(connect("wlan0", "office", Security::Personal, "hunter2"));
        assert!(
            matches!(
                fake.next_call().await,
                Call::AddAndActivate { psk: Some(psk), .. } if psk == "hunter2"
            ),
            "the new password reaches NetworkManager"
        );
        // the second join replaces the first activation, whose profile goes; the second comes up
        // and stays
        assert_eq!(fake.next_call().await, Call::Delete(first.clone()));
        let second = fake
            .path_of(|nm| nm.saved_path("office").filter(|path| *path != first))
            .await;
        assert_eq!(fake.next_call().await, Call::Save(second));
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_saved_open_twin_doesnt_join_a_protected_network_of_its_name() {
    local(async {
        let bus = PrivateBus::start();
        // the network added a password: the saved profile is the open one's
        let scenario = laptop(
            &[
                access_point("office", 95, 2462, "open", ""),
                access_point("office", 70, 5500, "wpa2", ""),
                "[[connection]]\nid = \"office\"\nkind = \"wifi\"\n".to_owned(),
            ]
            .concat(),
        );
        let mut fake = Fake::start(&bus, &scenario).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running
            .mailbox
            .act(connect("wlan0", "office", Security::Personal, "hunter2"));
        assert_eq!(
            fake.next_call().await,
            Call::AddAndActivate {
                ssid: b"office".to_vec(),
                key_management: Some("wpa-psk".into()),
                psk: Some("hunter2".into()),
                persist: Some("memory".into()),
                device: WIFI.into(),
                specific_object: fake.access_point_path("office", 5500).unwrap(),
            }
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_join_takes_the_strongest_access_point_of_the_security_the_row_showed() {
    local(async {
        // an open access point of the protected network's name, stronger than all of them
        let aps = [
            access_point("office", 30, 2412, "wpa2", ""),
            access_point("office", 70, 5500, "wpa2", ""),
            access_point("office", 95, 2462, "open", ""),
        ]
        .concat();
        let join = |security| connect("wlan0", "office", security, "hunter2");
        // a join saves the profile, which the next join of the name would activate: one fake each
        for (security, key_management, psk, frequency) in [
            (Security::Personal, Some("wpa-psk"), Some("hunter2"), 5500),
            (Security::Open, None, None, 2462),
        ] {
            let bus = PrivateBus::start();
            let mut fake = Fake::start(&bus, &laptop(&aps)).await;
            let dir = TempDir::new().unwrap();
            let mut running = start(&bus, counters_file(&dir));
            running.reach(&Availability::Available).await;

            // a network that has no access point of that security isn't joined as another one
            running.mailbox.act(join(Security::EnhancedOpen));
            fake.assert_no_call().await;

            // the open twin is the strongest of the name, and the user asked for the protected
            // network
            running.mailbox.act(join(security));
            assert_eq!(
                fake.next_call().await,
                Call::AddAndActivate {
                    ssid: b"office".to_vec(),
                    key_management: key_management.map(Into::into),
                    psk: psk.map(Into::into),
                    persist: Some("memory".into()),
                    device: WIFI.into(),
                    specific_object: fake.access_point_path("office", frequency).unwrap(),
                }
            );
            running.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_vpn_is_activated_and_deactivated_by_its_uuid() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(activate("uuid-work"));
        assert_eq!(
            fake.next_call().await,
            Call::Activate {
                connection: fake.saved_path("work").unwrap(),
                device: "/".into(),
                specific_object: "/".into(),
            }
        );
        // NetworkManager brings it up
        let state = until(&mut running.snapshot, |state| {
            state.active.iter().any(|active| {
                active.kind == ConnectionKind::Vpn && active.state == ActiveState::Activated
            })
        })
        .await;
        let vpn = state
            .active
            .iter()
            .find(|active| active.kind == ConnectionKind::Vpn)
            .unwrap();
        assert_eq!(vpn.uuid, uuid("uuid-work"));
        // a VPN isn't the primary connection: the one it runs over is
        assert_eq!(state.primary.clone().unwrap().uuid, uuid("uuid-home"));

        running.mailbox.act(deactivate("uuid-work"));
        assert_eq!(
            fake.next_call().await,
            Call::Deactivate(fake.active_path("work").unwrap())
        );
        // unknown ones ask nothing
        running.mailbox.act(deactivate("uuid-nothing"));
        running.mailbox.act(activate("uuid-nothing"));
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_action_networkmanager_never_answers_leaves_the_service_serving() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        fake.hang_on_activate().await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        let (home, work) = (
            fake.saved_path("home").unwrap(),
            fake.saved_path("work").unwrap(),
        );
        running.mailbox.act(activate("uuid-work"));
        assert!(matches!(fake.next_call().await, Call::Activate { .. }));
        // another connection: the hung call holds up no other action, though the bus gives it 5 s
        running.mailbox.act(forget("uuid-home"));
        let next = timeout(Duration::from_secs(2), fake.calls.recv())
            .await
            .expect("an action for another connection waited for the hung call");
        assert_eq!(next, Some(Call::Delete(home)));
        // the same connection: its actions keep their order, so this one waits for the hung call,
        // which the bus ends after 5 s
        running.mailbox.act(forget("uuid-work"));
        let next = timeout(Duration::from_secs(8), fake.calls.recv())
            .await
            .expect("the next action never reached NetworkManager");
        assert_eq!(next, Some(Call::Delete(work)));
        assert_eq!(availability(&running), Availability::Available);

        // a hung call is no reason to ignore the stop: well inside the runtime's 1 s grace
        fake.add_connection("id = \"again\"\nuuid = \"uuid-again\"\nkind = \"vpn\"\n")
            .await
            .unwrap();
        until(&mut running.snapshot, |state| {
            state.connections.iter().any(|saved| saved.id == "again")
        })
        .await;
        running.mailbox.act(activate("uuid-again"));
        assert!(matches!(fake.next_call().await, Call::Activate { .. }));
        let stopping = std::time::Instant::now();
        running.shutdown().await;
        assert!(
            stopping.elapsed() < Duration::from_millis(500),
            "the stop took {:?}",
            stopping.elapsed()
        );
    })
    .await;
}

#[tokio::test]
async fn a_signal_is_served_while_an_action_waits_for_networkmanager() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        fake.hang_on_activate().await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(activate("uuid-work"));
        assert!(matches!(fake.next_call().await, Call::Activate { .. }));
        // the call has 5 s: a change of another object is in the state well before
        fake.set_ipv4("wlan0", &["10.0.0.7/8"]).await.unwrap();
        timeout(
            Duration::from_secs(2),
            until(&mut running.snapshot, |state| {
                device(state, "wlan0")
                    .is_some_and(|wifi| wifi.ipv4.first().map(|ip| ip.prefix) == Some(8))
            }),
        )
        .await
        .expect("a signal waited for the action");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn networking_is_switched_off_and_on_through_the_action() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        assert!(state(&running).networking_enabled);

        running.mailbox.act(SetNetworkingEnabled { enabled: false });
        assert_eq!(fake.next_call().await, Call::SetNetworkingEnabled(false));
        let off = until(&mut running.snapshot, |state| {
            !state.networking_enabled
                && state
                    .devices
                    .iter()
                    .all(|device| device.state == DeviceState::Unmanaged)
        })
        .await;
        assert!(off.primary.is_none());

        running.mailbox.act(SetNetworkingEnabled { enabled: true });
        assert_eq!(fake.next_call().await, Call::SetNetworkingEnabled(true));
        until(&mut running.snapshot, |state| {
            state.networking_enabled
                && state
                    .devices
                    .iter()
                    .all(|device| device.state != DeviceState::Unmanaged)
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn of_several_writes_waiting_for_a_slow_one_only_the_last_is_sent() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        fake.slow_wireless_enabled(Duration::from_millis(600)).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetWirelessEnabled { enabled: false });
        assert_eq!(fake.next_call().await, Call::SetWirelessEnabled(false));
        for enabled in [true, false] {
            running.mailbox.act(SetWirelessEnabled { enabled });
        }
        // the one in between is replaced by the last, which waits for the first's answer
        assert_eq!(fake.next_call().await, Call::SetWirelessEnabled(false));
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

/// With a fake whose calls hang, a demand starts them, and the next action still reaches
/// NetworkManager once the bus's 5 s are over, as often as a read is tried again (`patience`).
async fn a_hung_demand_call_delays_the_next_action_by_the_timeout_only(
    hang: Hang,
    patience: Duration,
) {
    let bus = PrivateBus::start();
    let mut fake = Fake::start(&bus, &laptop("")).await;
    match hang {
        Hang::Scan => fake.hang_on_scan().await,
        Hang::Saved => fake.hang_on_saved().await,
    }
    let dir = TempDir::new().unwrap();
    let mut running = start(&bus, counters_file(&dir));
    running.reach(&Availability::Available).await;

    running.mailbox.demand(wanting(true, false, &[]));
    if matches!(hang, Hang::Scan) {
        assert_eq!(fake.next_call().await, Call::RequestScan(WIFI.into()));
    }
    running.mailbox.act(SetWirelessEnabled { enabled: false });
    timeout(patience, async {
        while fake.calls.recv().await != Some(Call::SetWirelessEnabled(false)) {}
    })
    .await
    .expect("the next action never reached NetworkManager");
    assert_eq!(availability(&running), Availability::Available);
    running.shutdown().await;
}

#[derive(Clone, Copy)]
enum Hang {
    Scan,
    Saved,
}

#[tokio::test]
async fn a_scan_networkmanager_never_answers_holds_the_service_for_the_timeout_only() {
    local(async {
        a_hung_demand_call_delays_the_next_action_by_the_timeout_only(
            Hang::Scan,
            Duration::from_secs(9),
        )
        .await;
    })
    .await;
}

#[tokio::test]
async fn saved_connections_networkmanager_never_answers_hold_the_service_for_the_timeout_only() {
    local(async {
        a_hung_demand_call_delays_the_next_action_by_the_timeout_only(
            Hang::Saved,
            Duration::from_secs(20),
        )
        .await;
    })
    .await;
}

#[tokio::test]
async fn the_other_actions_reach_networkmanager() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        let work = fake.saved_path("work").unwrap();
        running.mailbox.act(disconnect("wlan0"));
        assert_eq!(fake.next_call().await, Call::Disconnect(WIFI.into()));
        running.mailbox.act(forget("uuid-work"));
        assert_eq!(fake.next_call().await, Call::Delete(work));
        running.mailbox.act(Rescan);
        assert_eq!(fake.next_call().await, Call::RequestScan(WIFI.into()));
        // within 10 s of the last scan, the next one waits
        running.mailbox.act(Rescan);
        running.mailbox.act(disconnect("eth9"));
        fake.assert_no_call().await;
        // a switched-off radio is the last thing to ask for: the fake takes the Wi-Fi down with it
        running.mailbox.act(SetWirelessEnabled { enabled: false });
        assert_eq!(fake.next_call().await, Call::SetWirelessEnabled(false));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn saved_connections_follow_the_settings_signals() {
    local(async {
        let bus = PrivateBus::start();
        let fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        fake.add_connection(
            "id = \"wg-home\"\nuuid = \"uuid-wg\"\nkind = \"wireguard\"\nautoconnect = false\n",
        )
        .await
        .unwrap();
        let state = until(&mut running.snapshot, |state| state.connections.len() == 3).await;
        // by name: home, wg-home, work
        assert_eq!(state.connections[1].id, "wg-home");
        assert_eq!(state.connections[1].kind, ConnectionKind::WireGuard);

        // the rename is told by the signal alone
        fake.rename_connection("work", "office vpn").await.unwrap();
        fake.updated("office vpn").await.unwrap();
        let state = until(&mut running.snapshot, |state| {
            state
                .connections
                .iter()
                .any(|saved| saved.id == "office vpn")
        })
        .await;
        let names: Vec<_> = state
            .connections
            .iter()
            .map(|saved| saved.id.as_str())
            .collect();
        assert_eq!(names, ["home", "office vpn", "wg-home"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn networkmanager_restarting_is_followed() {
    local(async {
        let bus = PrivateBus::start();
        let fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        fake.stop().await;
        running
            .reach(&Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                detail: "NetworkManager left the system bus".into(),
            })
            .await;
        assert!(
            timeout(QUIET, running.availability.changed())
                .await
                .is_err(),
            "restarted without NetworkManager: {:?}",
            availability(&running)
        );

        let _fake = Fake::start(&bus, &format!("connectivity = \"portal\"\n{}", laptop(""))).await;
        running.reach(&Availability::Available).await;
        assert_eq!(state(&running).connectivity, Connectivity::Portal);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_networkmanager_the_service_waits_for_it() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running
            .reach(&Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                detail: "NetworkManager isn't running".into(),
            })
            .await;
        assert!(
            timeout(QUIET, running.availability.changed())
                .await
                .is_err()
        );

        let _fake = Fake::start(&bus, &laptop("")).await;
        running.reach(&Availability::Available).await;
        assert_eq!(state(&running).devices.len(), 2);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn ending_the_demand_ends_every_timer() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        // the strengths move when a scan ends: before the state is taken, not after
        fake.scan_takes(Duration::ZERO).await;
        let dir = TempDir::new().unwrap();
        let counters = dir.path().join("dev");
        write_counters(
            &counters,
            &[("lo", 5, 5), ("wlan0", 1_000, 100), ("enp3s0", 0, 0)],
        );
        let mut running = start(&bus, counters.clone());
        running.reach(&Availability::Available).await;

        // loopback is counted, but isn't a device NetworkManager lists
        running
            .mailbox
            .demand(wanting(true, false, &["wlan0", "enp3s0", "lo"]));
        let traffic = |snapshot: &SnapshotOf<Network>, device: &str| {
            snapshot
                .answer_of(&traffic_of(device))
                .map(|rates| (rates.rx_bytes_per_second, rates.tx_bytes_per_second))
        };
        let answered = until(&mut running.snapshot, |snapshot| {
            traffic(snapshot, "wlan0").is_some()
                && traffic(snapshot, "enp3s0").is_some()
                && !snapshot.access_points.is_empty()
        })
        .await;
        assert_eq!(traffic(&answered, "enp3s0"), Some((0.0, 0.0)));
        assert_eq!(traffic(&answered, "wlan0"), Some((0.0, 0.0)));
        assert_eq!(
            traffic(&answered, "lo"),
            None,
            "a device NetworkManager doesn't list stays unknown"
        );
        write_counters(
            &counters,
            &[("lo", 5, 5), ("wlan0", 3_500, 600), ("enp3s0", 0, 0)],
        );
        // a real clock: the rates are the bytes over the time between two samples, about 1 s
        until(&mut running.snapshot, |snapshot| {
            traffic(snapshot, "wlan0").is_some_and(|(rx, tx)| rx > 0.0 && tx > 0.0)
        })
        .await;
        assert_eq!(fake.next_call().await, Call::RequestScan(WIFI.into()));

        running.mailbox.demand(wanting(false, false, &[]));
        let ended = until(&mut running.snapshot, |snapshot| {
            snapshot.answers.is_empty() && snapshot.access_points.is_empty()
        })
        .await;
        let shown = (*ended.value).clone();
        while fake.calls.try_recv().is_ok() {}
        tokio::time::pause();
        let mut inotify = Inotify::init().unwrap();
        inotify
            .watches()
            .add(&counters, WatchMask::OPEN | WatchMask::ACCESS)
            .unwrap();

        tokio::time::sleep(A_DAY).await;
        let mut buffer = [0; 1024];
        match inotify.read_events(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            other => panic!(
                "the counters were read without demand: {:?} events",
                other.map(Iterator::count)
            ),
        }
        assert!(fake.calls.try_recv().is_err(), "scanned without demand");
        assert_eq!(state(&running), shown);
        running.shutdown().await;
    })
    .await;
}

/// The error name of a refused call, which NetworkManager reads.
fn refusal(answer: Answered) -> String {
    match answer.expect_err("the call should have been refused") {
        zbus::Error::MethodError(name, _, _) => name.as_str().to_owned(),
        other => panic!("not an error reply: {other:?}"),
    }
}

/// A service that wants requests for secrets, with the agent registered.
async fn with_the_agent(bus: &PrivateBus, dir: &TempDir) -> (Fake, Running) {
    let mut fake = Fake::start(bus, &laptop("")).await;
    let mut running = start(bus, counters_file(dir));
    running.reach(&Availability::Available).await;
    running.mailbox.demand(wanting(false, true, &[]));
    assert_eq!(
        fake.next_call().await,
        Call::RegisterAgent {
            identifier: "org.atria.network".into(),
            capabilities: 0
        }
    );
    (fake, running)
}

const WIFI_SECURITY: &str = "802-11-wireless-security";
const ALLOW_INTERACTION: u32 = 0x1;
const REQUEST_NEW: u32 = 0x2;

#[tokio::test]
async fn a_request_for_secrets_waits_for_the_user_and_the_answer_goes_back() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let asked = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let request = &state.secret_requests[0];
        assert_eq!(request.connection.id, "home");
        assert_eq!(request.connection.uuid, uuid("uuid-home"));
        assert_eq!(request.setting, WIFI_SECURITY);
        assert_eq!(request.reason, SecretReason::Missing);
        assert_eq!(
            request
                .fields
                .iter()
                .map(|field| (field.key.as_str(), field.secret))
                .collect::<Vec<_>>(),
            [("psk", true)]
        );
        assert!(!asked.is_finished(), "the call waits for the user");

        running
            .mailbox
            .act(answer(request.id, vec![Secret::from("hunter2")]));
        let given = asked.await.unwrap().unwrap();
        assert_eq!(
            String::try_from(given[WIFI_SECURITY]["psk"].clone()).unwrap(),
            "hunter2"
        );
        until(&mut running.snapshot, |state| {
            state.secret_requests.is_empty()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

const WIREGUARD: &str = "wireguard";
const PEER: &str = "aGVsbG8gd29ybGQgdGhpcyBpcyBub3QgYSByZWFsIGtleQ=";

#[tokio::test]
async fn a_wireguard_request_asks_the_key_and_the_peers_and_answers_with_peers() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let peer_hint = format!("peers.{PEER}.preshared-key");
        let asked = fake.get_secrets(
            "home",
            WIREGUARD,
            &["private-key", peer_hint.as_str()],
            ALLOW_INTERACTION,
        );
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let request = &state.secret_requests[0];
        assert_eq!(request.setting, WIREGUARD);
        assert_eq!(
            request
                .fields
                .iter()
                .map(|field| (field.key.as_str(), field.secret))
                .collect::<Vec<_>>(),
            [("private-key", true), (peer_hint.as_str(), true)]
        );
        running.mailbox.act(answer(
            request.id,
            vec![Secret::from("the-key"), Secret::from("the-psk")],
        ));
        let given = asked.await.unwrap().unwrap();
        assert_eq!(
            String::try_from(given[WIREGUARD]["private-key"].clone()).unwrap(),
            "the-key"
        );
        let peers: Vec<HashMap<String, OwnedVariant>> =
            given[WIREGUARD]["peers"].clone().try_into().unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(
            String::try_from(peers[0]["public-key"].clone()).unwrap(),
            PEER
        );
        assert_eq!(
            String::try_from(peers[0]["preshared-key"].clone()).unwrap(),
            "the-psk"
        );
        until(&mut running.snapshot, |state| {
            state.secret_requests.is_empty()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_wireguard_request_without_hints_asks_the_private_key() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let _asked = fake.get_secrets("home", WIREGUARD, &[], ALLOW_INTERACTION);
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let keys: Vec<_> = state.secret_requests[0]
            .fields
            .iter()
            .map(|field| field.key.as_str())
            .collect();
        assert_eq!(keys, ["private-key"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_wrong_secret_is_asked_again_and_the_request_says_so() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let first = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        running.mailbox.act(answer(
            state.secret_requests[0].id,
            vec![Secret::from("wrong")],
        ));
        first.await.unwrap().unwrap();
        until(&mut running.snapshot, |state| {
            state.secret_requests.is_empty()
        })
        .await;

        // NetworkManager's activation failed on that secret and asks once more
        let again = fake.get_secrets(
            "home",
            WIFI_SECURITY,
            &["psk"],
            ALLOW_INTERACTION | REQUEST_NEW,
        );
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let request = &state.secret_requests[0];
        assert_eq!(request.reason, SecretReason::Rejected);
        assert!(request.id > 1, "ids count up: {}", request.id);
        running
            .mailbox
            .act(answer(request.id, vec![Secret::from("right")]));
        let given = again.await.unwrap().unwrap();
        assert_eq!(
            String::try_from(given[WIFI_SECURITY]["psk"].clone()).unwrap(),
            "right"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_user_cancelling_ends_the_call_with_user_canceled() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let asked = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        running.mailbox.act(cancel(state.secret_requests[0].id));
        assert_eq!(
            refusal(asked.await.unwrap()),
            format!("{AGENT_ERROR}.UserCanceled")
        );
        until(&mut running.snapshot, |state| {
            state.secret_requests.is_empty()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn networkmanager_cancelling_takes_the_request_away() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let asked = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        fake.cancel_get_secrets("home", WIFI_SECURITY)
            .await
            .unwrap();
        until(&mut running.snapshot, |state| {
            state.secret_requests.is_empty()
        })
        .await;
        assert_eq!(
            refusal(asked.await.unwrap()),
            format!("{AGENT_ERROR}.AgentCanceled")
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn asking_again_for_a_setting_replaces_the_request_that_waits() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let old = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        let first = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let new = fake.get_secrets(
            "home",
            WIFI_SECURITY,
            &["psk"],
            ALLOW_INTERACTION | REQUEST_NEW,
        );
        let second = until(&mut running.snapshot, |state| {
            state
                .secret_requests
                .first()
                .is_some_and(|request| request.reason == SecretReason::Rejected)
        })
        .await;
        assert_eq!(second.secret_requests.len(), 1);
        assert_ne!(second.secret_requests[0].id, first.secret_requests[0].id);
        assert_eq!(
            refusal(old.await.unwrap()),
            format!("{AGENT_ERROR}.AgentCanceled")
        );
        assert!(!new.is_finished());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn only_networkmanager_may_call_the_agent() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;
        let agent = fake.agent().unwrap();
        let stranger = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();

        let refused = fake.ask(
            &stranger,
            "home",
            WIFI_SECURITY,
            &["psk"],
            ALLOW_INTERACTION,
        );
        assert_eq!(
            refusal(refused.await.unwrap()),
            format!("{AGENT_ERROR}.PermissionDenied")
        );
        assert_eq!(state(&running).secret_requests, Vec::new());

        // nor may it cancel what NetworkManager asked
        let home = fake.saved_path("home").unwrap();
        let asked = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let cancelled = stranger
            .call_method(
                Some(agent.as_str()),
                AGENT_PATH,
                Some(AGENT),
                "CancelGetSecrets",
                &(ObjectPath::try_from(home.as_str()).unwrap(), WIFI_SECURITY),
            )
            .await;
        assert!(cancelled.is_err());
        assert_eq!(state(&running).secret_requests.len(), 1);
        assert!(!asked.is_finished());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_interaction_or_for_another_setting_the_answer_is_no_secrets_at_once() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, running) = with_the_agent(&bus, &dir).await;

        let silent = fake.get_secrets("home", WIFI_SECURITY, &["psk"], 0);
        assert_eq!(
            refusal(silent.await.unwrap()),
            format!("{AGENT_ERROR}.NoSecrets")
        );
        let vpn = fake.get_secrets("home", "vpn", &["password"], ALLOW_INTERACTION);
        assert_eq!(
            refusal(vpn.await.unwrap()),
            format!("{AGENT_ERROR}.NoSecrets")
        );
        assert_eq!(state(&running).secret_requests, Vec::new());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_that_doesnt_fit_the_request_leaves_it_asked() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;

        let asked = fake.get_secrets(
            "home",
            "802-1x",
            &["password", "private-key-password"],
            ALLOW_INTERACTION,
        );
        let state = until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;
        let id = state.secret_requests[0].id;
        assert_eq!(state.secret_requests[0].fields.len(), 2);
        for values in [
            vec![Secret::from("only one")],
            vec![Secret::from("one"), Secret::from("")],
        ] {
            running.mailbox.act(answer(id, values));
        }
        running
            .mailbox
            .act(answer(id + 1, vec![Secret::from("a"), Secret::from("b")]));
        // the actions are in order: once this one is through, the others were
        running
            .mailbox
            .act(answer(id, vec![Secret::from("pass"), Secret::from("key")]));
        let given = asked.await.unwrap().unwrap();
        assert_eq!(
            String::try_from(given["802-1x"]["password"].clone()).unwrap(),
            "pass"
        );
        assert_eq!(
            String::try_from(given["802-1x"]["private-key-password"].clone()).unwrap(),
            "key"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_agent_is_registered_only_while_requests_are_wanted() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        // without a window that shows requests NetworkManager has no agent to ask
        fake.assert_no_call().await;
        assert_eq!(fake.agent(), None);

        running.mailbox.demand(wanting(false, true, &[]));
        assert!(matches!(fake.next_call().await, Call::RegisterAgent { .. }));
        let asked = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;

        // the dialog goes: the agent is taken back, and what waited has no one to ask
        running.mailbox.demand(wanting(false, false, &[]));
        assert_eq!(fake.next_call().await, Call::UnregisterAgent);
        assert_eq!(
            refusal(asked.await.unwrap()),
            format!("{AGENT_ERROR}.NoSecrets")
        );
        until(&mut running.snapshot, |state| {
            state.secret_requests.is_empty()
        })
        .await;

        running.mailbox.demand(wanting(false, true, &[]));
        assert!(matches!(fake.next_call().await, Call::RegisterAgent { .. }));
        running.shutdown().await;
        assert_eq!(fake.next_call().await, Call::UnregisterAgent);
    })
    .await;
}

#[tokio::test]
async fn the_agent_is_registered_again_when_networkmanager_restarts() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (fake, mut running) = with_the_agent(&bus, &dir).await;
        let asked = fake.get_secrets("home", WIFI_SECURITY, &["psk"], ALLOW_INTERACTION);
        until(&mut running.snapshot, |state| {
            !state.secret_requests.is_empty()
        })
        .await;

        fake.stop().await;
        running
            .reach(&Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                detail: "NetworkManager left the system bus".into(),
            })
            .await;
        drop(asked);
        let mut fake = Fake::start(&bus, &laptop("")).await;
        running.reach(&Availability::Available).await;
        assert!(matches!(fake.next_call().await, Call::RegisterAgent { .. }));
        assert_eq!(state(&running).secret_requests, Vec::new());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_20_s_call_holds_up_no_action_no_signal_and_no_stop() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        fake.slow_wireless_enabled(Duration::from_secs(20)).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        let work = fake.saved_path("work").unwrap();

        running.mailbox.act(SetWirelessEnabled { enabled: false });
        assert_eq!(fake.next_call().await, Call::SetWirelessEnabled(false));
        let slow = std::time::Instant::now();
        // an action for another target goes out at once
        running.mailbox.act(forget("uuid-work"));
        let next = timeout(Duration::from_secs(1), fake.calls.recv())
            .await
            .expect("an action waited for the slow call");
        assert_eq!(next, Some(Call::Delete(work)));
        // a signal reaches the state
        fake.set_ipv4("wlan0", &["10.0.0.7/8"]).await.unwrap();
        timeout(
            Duration::from_secs(1),
            until(&mut running.snapshot, |state| {
                device(state, "wlan0")
                    .is_some_and(|wifi| wifi.ipv4.first().map(|ip| ip.prefix) == Some(8))
            }),
        )
        .await
        .expect("a signal waited for the slow call");
        // joining a new network is a call too, on its device's order
        running
            .mailbox
            .act(connect("wlan0", "cafe", Security::Open, ""));
        let next = timeout(Duration::from_secs(1), fake.calls.recv())
            .await
            .expect("a join waited for the slow call");
        assert!(
            matches!(next, Some(Call::AddAndActivate { .. })),
            "{next:?}"
        );
        assert!(slow.elapsed() < Duration::from_secs(3));
        assert_eq!(availability(&running), Availability::Available);

        // a stop during the call ends at once
        let stopping = std::time::Instant::now();
        running.shutdown().await;
        assert!(
            stopping.elapsed() < Duration::from_millis(100),
            "the stop took {:?}",
            stopping.elapsed()
        );
    })
    .await;
}

#[test]
fn what_the_windows_read_ask_and_place_is_the_services_demand() {
    use atria_core::definition::{Demanded, Service as _, Value};

    let definition = Network::definition();
    let mut demanded = Demanded::default();
    demanded.read(NetworkView::ACCESS_POINTS);
    demanded.call("Network", "traffic", vec![Value::from("wlan0")], 1.0);
    demanded.call("Network", "activity-network-secret-agent", Vec::new(), 1.0);
    let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert!(demand.reads(NetworkView::ACCESS_POINTS));
    assert_eq!(
        demand
            .queries::<Traffic>()
            .map(|traffic| traffic.device_id.as_str())
            .collect::<Vec<_>>(),
        ["wlan0"]
    );
    assert!(demand.placed::<NetworkSecretAgent>().is_some());
    assert_eq!(
        definition.demand(&Demanded::default(), &mut |_| {}),
        Demand::default()
    );
}

#[tokio::test]
async fn an_activation_is_done_when_the_connection_is_activated() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let running = start(&bus, counters_file(&dir));
        let mut running = running;
        running.reach(&Availability::Available).await;

        let key = running.call(activate("uuid-work"));
        assert!(matches!(fake.next_call().await, Call::Activate { .. }));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_refused_activation_fails_with_not_allowed() {
    local(async {
        let bus = PrivateBus::start();
        let fake = Fake::start(&bus, &laptop("")).await;
        fake.refuse(
            "ActivateConnection",
            "org.freedesktop.NetworkManager.PermissionDenied",
            "not for you",
        );
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        let key = running.call(activate("uuid-work"));
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<NetworkFailureReason>()
                .map(|failure| failure.reason),
            Some(NetworkFailureReason::NotAllowed)
        );
        // the next call goes through
        let again = running.call(activate("uuid-work"));
        assert_eq!(running.attempt_ended(&again).await, AttemptValue::DONE);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_unknown_saved_connection_fails_not_found() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        let key = running.call(activate("uuid-nothing"));
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<NetworkFailureReason>()
                .map(|failure| failure.reason),
            Some(NetworkFailureReason::NotFound)
        );
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}

/// The attempt of bringing `home` up, which the fake then fails for the device's `reason`.
async fn a_failed_activation(reason: Option<u32>) -> AttemptValue {
    let value = Rc::new(RefCell::new(AttemptValue::IDLE));
    let out = Rc::clone(&value);
    local(async move {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        if let Some(reason) = reason {
            fake.fail_reason(reason).await;
        }
        fake.take_down("home").await.unwrap();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        until(&mut running.snapshot, |state| {
            device(state, "wlan0").is_some_and(|wifi| wifi.state == DeviceState::Disconnected)
        })
        .await;

        let key = running.call(activate("uuid-home"));
        assert!(matches!(fake.next_call().await, Call::Activate { .. }));
        fake.fail("home").await.unwrap();
        *out.borrow_mut() = running.attempt_ended(&key).await;
        running.shutdown().await;
    })
    .await;
    value.take()
}

#[tokio::test]
async fn a_connection_that_needs_a_password_ends_failed_no_secrets() {
    let value = a_failed_activation(None).await;
    assert_eq!(
        value
            .failure::<NetworkFailureReason>()
            .map(|failure| failure.reason),
        Some(NetworkFailureReason::NoSecrets)
    );
    assert!(value.failed.is_some_and(|failed| !failed.detail.is_empty()));
}

#[tokio::test]
async fn a_connection_out_of_range_ends_failed_ssid_not_found() {
    let value = a_failed_activation(Some(53)).await;
    assert_eq!(
        value
            .failure::<NetworkFailureReason>()
            .map(|failure| failure.reason),
        Some(NetworkFailureReason::SsidNotFound)
    );
}

#[tokio::test]
async fn networkmanager_vanishing_mid_activation_fails_unavailable() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        fake.hang_on_activate().await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        let key = running.call(activate("uuid-work"));
        assert!(matches!(fake.next_call().await, Call::Activate { .. }));
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        fake.nm.stop().await;
        let value = running.attempt_ended(&key).await;
        // the bus answers the call of a daemon that left with `NoReply`, which can come before the
        // service sees the name go
        assert!(
            matches!(
                value
                    .failure::<NetworkFailureReason>()
                    .map(|failure| failure.reason),
                Some(NetworkFailureReason::Unavailable | NetworkFailureReason::TimedOut)
            ),
            "{value:?}"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn set_active_false_is_done_when_the_connection_is_down_and_when_it_was_down_already() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        let down = running.call(deactivate("uuid-work"));
        assert_eq!(
            running.attempt_ended(&down).await,
            AttemptValue::DONE,
            "it was down already"
        );
        fake.assert_no_call().await;
        let key = running.call(deactivate("uuid-home"));
        assert!(matches!(fake.next_call().await, Call::Deactivate(_)));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_activation_networkmanager_started_feeds_the_attempt_only_while_watched() {
    local(async {
        let bus = PrivateBus::start();
        let fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        let key = AttemptKey::new(
            "Network",
            "set-active",
            [atria_core::definition::TargetValue::of(
                &atria_core::definition::Value::from("uuid-home"),
            )],
        );
        let up = |state: &SnapshotOf<Network>| {
            device(state, "wlan0").is_some_and(|wifi| wifi.state == DeviceState::Connected)
        };
        let down = |state: &SnapshotOf<Network>| {
            device(state, "wlan0").is_some_and(|wifi| wifi.state == DeviceState::Disconnected)
        };

        // nobody watches: nothing is recorded
        fake.take_down("home").await.unwrap();
        until(&mut running.snapshot, down).await;
        fake.autoconnect("home").await.unwrap();
        until(&mut running.snapshot, up).await;
        assert_eq!(running.attempts.len(), 0);

        fake.take_down("home").await.unwrap();
        until(&mut running.snapshot, down).await;
        running.attempts.set_watched(std::slice::from_ref(&key));
        fake.autoconnect("home").await.unwrap();
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn connect_access_point_ends_with_the_join() {
    local(async {
        let bus = PrivateBus::start();
        let aps = access_point("office", 70, 2412, "wpa2", "password = \"hunter2\"");
        let mut fake = Fake::start(&bus, &laptop(&aps)).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;

        // a new network
        let key = running.call(join_office());
        assert!(matches!(
            fake.next_call().await,
            Call::AddAndActivate { .. }
        ));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        // a network of a device that isn't there
        let missing = running.call(connect("wlan9", "office", Security::Personal, "hunter2"));
        let value = running.attempt_ended(&missing).await;
        assert_eq!(
            value
                .failure::<NetworkFailureReason>()
                .map(|failure| failure.reason),
            Some(NetworkFailureReason::NotFound)
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_device_shows_its_own_mac_gateways_and_name_servers() {
    local(async {
        let bus = PrivateBus::start();
        let _fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));

        running.reach(&Availability::Available).await;
        let state = state(&running);
        let (wired, wifi) = (&state.devices[0], &state.devices[1]);
        assert_eq!(wired.hw_address.len(), 17);
        assert_ne!(wired.hw_address, wifi.hw_address);
        assert_eq!(wifi.ipv4_gateway, Some("192.168.0.1".parse().unwrap()));
        assert_eq!(wifi.ipv6_gateway, Some("fe80::1".parse().unwrap()));
        assert_eq!(
            wifi.dns,
            [
                "192.168.0.1".parse::<IpAddr>().unwrap(),
                "fe80::1".parse().unwrap()
            ]
        );
        assert_eq!((wired.ipv4_gateway, wired.dns.len()), (None, 0));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn autoconnect_changes_only_that_setting_and_only_when_it_differs() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = Fake::start(&bus, &laptop("")).await;
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, counters_file(&dir));
        running.reach(&Availability::Available).await;
        let home = fake.path_of(|nm| nm.saved_path("home")).await;

        running.mailbox.act(autoconnect("uuid-home", false));
        assert_eq!(
            fake.next_call().await,
            Call::Update2 {
                path: home,
                flags: 0,
                changed: vec!["connection.autoconnect".into()],
                dropped: Vec::new(),
            }
        );
        until(&mut running.snapshot, |state| {
            state
                .connections
                .iter()
                .any(|saved| saved.id == "home" && !saved.autoconnect)
        })
        .await;

        // as asked already
        running.mailbox.act(autoconnect("uuid-home", false));
        fake.assert_no_call().await;
        running.shutdown().await;
    })
    .await;
}
