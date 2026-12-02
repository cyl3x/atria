//! What the `Network` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`NetworkState`] onto them, its actions, its query and its
//! activity.

use atria_core::Secret;
use atria_core::definition::{Action, Activity, Project, Query, Shape, View};

use crate::state::{
    AccessPoint, ActiveConnection, ActiveState, Address, Band, ConnectionKind, Connectivity,
    Device, DeviceKind, DeviceState, GlobalState, NetworkState, Primary, SavedConnection,
    SecretField, SecretReason, SecretRequest, Security,
};

/// An IP address with its prefix length, such as `192.168.1.20` and 24.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct NetworkAddress {
    /// The address as text.
    pub address: String,
    /// Up to 32 for IPv4, up to 128 for IPv6.
    pub prefix: u8,
}

/// A Wi-Fi network as one Wi-Fi device sees it: the strongest access point of its name, or the
/// one the device is connected to.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct NetworkAccessPoint {
    /// Unique in `Network.access-points`: the device and the network's name.
    pub id: String,
    /// The id of the Wi-Fi device that sees it, such as `wlan0`.
    pub device_id: String,
    /// The network's name.
    pub ssid: String,
    /// Signal strength, 0 to 1.
    pub strength: f64,
    /// How it is secured.
    pub security: Security,
    /// The frequency band it uses.
    pub band: Band,
    /// Whether the device is connected to it.
    pub active: bool,
    /// Whether a connection for its name and security is saved, so joining needs no password.
    pub saved: bool,
}

/// A connection, by UUID and name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct NetworkConnectionRef {
    /// Its UUID, which the actions take.
    pub id: String,
    /// Its name, such as the network's name or `Wired connection 1`.
    pub name: String,
}

/// A network device, such as a Wi-Fi card or an Ethernet port.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct NetworkDevice {
    /// Its interface name, such as `wlan0`, which the actions take.
    pub id: String,
    /// What kind of device it is.
    pub kind: DeviceKind,
    /// Where it is in connecting.
    pub state: DeviceState,
    /// For a wired device, the link speed in Mb/s; meaningful while `has-link-speed`.
    #[shape(has_doc = "Whether `link-speed` is known: a wired device with a cable.")]
    pub link_speed: Option<u32>,
    /// Its IPv4 addresses.
    pub ipv4: Vec<NetworkAddress>,
    /// Its IPv6 addresses, link-local ones included.
    pub ipv6: Vec<NetworkAddress>,
    /// Its MAC address, such as `AA:BB:CC:DD:EE:FF`; empty where it has none.
    pub hw_address: String,
    /// The IPv4 gateway; empty without one.
    pub ipv4_gateway: String,
    /// The IPv6 gateway; empty without one.
    pub ipv6_gateway: String,
    /// The DNS servers it uses, IPv4 ones first.
    pub dns: Vec<String>,
    /// The connection up on it; meaningful while `has-connection`.
    #[shape(has_doc = "Whether `connection` is known: it is meaningful only while this is true.")]
    pub connection: Option<NetworkConnectionRef>,
    /// For Wi-Fi, the network it's connected to; meaningful while `has-access-point`.
    #[shape(
        has_doc = "Whether `access-point` is known: it is meaningful only while this is true."
    )]
    pub access_point: Option<NetworkAccessPoint>,
}

/// The traffic through one device over the last second.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct NetworkTraffic {
    /// Whether the rates are measured: false until the second sample, a second after the
    /// first ask, and for a device the manager doesn't list.
    pub known: bool,
    /// Bytes received per second over the last second.
    pub rx_bytes_per_second: f64,
    /// Bytes sent per second over the last second.
    pub tx_bytes_per_second: f64,
}

/// A connection that is up, or on its way up or down.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct NetworkActiveConnection {
    /// Its profile's UUID, which `Network.set-active` takes.
    pub id: String,
    /// Its profile's name.
    pub name: String,
    /// What kind of connection it is.
    pub kind: ConnectionKind,
    /// Where it is in coming up or going down.
    pub state: ActiveState,
    /// Whether the internet's traffic goes through it.
    pub default_route: bool,
    /// Whether something other than NetworkManager set it up, such as a container's bridge.
    pub external: bool,
    /// The ids of the devices it's up on; for a VPN, its tunnel once it has one.
    pub device_ids: Vec<String>,
}

/// A saved connection: what `Network.set-active` can start.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct NetworkSavedConnection {
    /// Its UUID, which `Network.set-active` and `Network.forget` take.
    pub id: String,
    /// Its name, such as the network's name.
    pub name: String,
    /// What kind of connection it is.
    pub kind: ConnectionKind,
    /// Whether NetworkManager connects it on its own when it can.
    pub autoconnect: bool,
    /// Whether its connection is up: an active connection with its UUID is `activated`.
    pub active: bool,
}

/// The connection the internet is reached through: the one a bar shows. With a VPN up, it's the
/// connection the VPN runs over. A struct of its own rather than a `NetworkActiveConnection`
/// because NetworkManager's primary connection comes with its access point and its device.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct NetworkPrimary {
    /// Its profile's UUID, as in `Network.active-connections` and `Network.saved-connections`.
    pub id: String,
    /// Its profile's name.
    pub name: String,
    /// What kind of connection it is.
    pub kind: ConnectionKind,
    /// The id of the device it runs on; meaningful while `has-device-id`.
    #[shape(has_doc = "Whether NetworkManager names the device it runs on.")]
    pub device_id: Option<String>,
    /// For Wi-Fi, the network; meaningful while `has-access-point`.
    #[shape(
        has_doc = "Whether `access-point` is known: it is meaningful only while this is true."
    )]
    pub access_point: Option<NetworkAccessPoint>,
}

/// One value a request for secrets asks the user for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct NetworkSecretField {
    /// NetworkManager's name for the value, such as `psk`, `wep-key0` or `password`: the key to
    /// map a translated label from. A `WireGuard` request has `private-key` and, for a peer's
    /// pre-shared key, `peers.<public key>.preshared-key`.
    pub id: String,
    /// What to call it, in English, such as `Password`, `Private key password`, `Private key` or
    /// `Pre-shared key (aGVsbG8g…)`, a peer's, with the first 8 characters of its public key. Map
    /// a peer's by its `peers.` prefix and `.preshared-key` suffix.
    pub label: String,
    /// Whether the value is hidden as it is typed; true for every field of the supported settings.
    pub secret: bool,
}

/// NetworkManager can't complete a connection without secrets and asks the user for them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct NetworkSecretRequest {
    /// Counts up with every request, as text, across restarts of the service; the answering
    /// actions take it.
    pub id: String,
    /// The connection that needs the secrets: a Wi-Fi network's profile, an 802.1X connection, a
    /// `WireGuard` profile.
    pub connection: NetworkConnectionRef,
    /// NetworkManager's setting that holds them: `802-11-wireless-security`, `802-1x` or
    /// `wireguard`.
    pub setting: String,
    /// Why they are asked.
    pub reason: SecretReason,
    /// What to ask for, in the order to show it; never empty.
    pub fields: Vec<NetworkSecretField>,
}

/// The network, from the network service on NetworkManager: devices, connections, Wi-Fi
/// networks, and traffic rates (`traffic(device-id)`).
///
/// Wi-Fi networks and traffic rates cost work, so they are read only while a counting window reads
/// `access-points` or a binding asks `traffic(device-id)`.
///
/// A connection NetworkManager can't complete on its own (a saved Wi-Fi network whose password
/// it doesn't hold, a wrong password, an 802.1X connection) asks the shell for its secrets: one
/// `secret-request`, which `answer-secret-request` answers with a value per field and
/// `cancel-secret-request` cancels. The shell is NetworkManager's secret agent only while a
/// `Logic` window places `NetworkSecretAgent {}`; without one NetworkManager fails such a
/// connection at once, as it does without an agent. Secrets are asked every time: the shell keeps
/// none. VPN secrets aren't asked.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Network", availability = "NetworkManager")]
pub struct NetworkView {
    /// How connected the computer is, as NetworkManager sees it.
    pub state: GlobalState,
    /// Whether the internet can be reached, as NetworkManager checked.
    pub connectivity: Connectivity,
    /// Whether networking is on; off is airplane mode for every device, as `set-networking-enabled`
    /// sets it.
    pub networking_enabled: bool,
    /// Whether Wi-Fi is switched on.
    pub wireless_enabled: bool,
    /// Whether the hardware switch lets Wi-Fi on; while it doesn't, Wi-Fi stays off.
    pub wireless_hardware_enabled: bool,
    /// The connection the internet is reached through; meaningful while `has-primary`.
    #[view(has_doc = "Whether `primary` is known: it is meaningful only while this is true.")]
    pub primary: Option<NetworkPrimary>,
    /// Every network device but loopback, in NetworkManager's order, unmanaged ones included. The
    /// `id`s stay while the device exists.
    #[view(key = id)]
    pub devices: Vec<NetworkDevice>,
    /// The connections that are up, VPNs included, in NetworkManager's order. The `id`s stay while
    /// the connection is up.
    #[view(key = id)]
    pub active_connections: Vec<NetworkActiveConnection>,
    /// The saved connections, by name. The `id`s stay while the profile exists.
    #[view(key = id)]
    pub saved_connections: Vec<NetworkSavedConnection>,
    /// The Wi-Fi networks in range, one per name and device: the connected one first, then by
    /// strength. The `id` stays while the device sees the network. While they are read, the
    /// service asks for a scan every 30 s.
    #[view(key = id, watched)]
    pub access_points: Vec<NetworkAccessPoint>,
    /// The oldest request for secrets that waits for the user; meaningful while
    /// `has-secret-request`. Empty unless a `Logic` window places `NetworkSecretAgent`.
    #[view(
        activity = NetworkSecretAgent,
        has_doc = "Whether a request for secrets waits: show the dialog."
    )]
    pub secret_request: Option<NetworkSecretRequest>,
    /// How many more requests wait behind this one.
    pub queued_secret_requests: u32,
}

impl Project<NetworkState> for NetworkView {
    fn project(state: &NetworkState, (): &()) -> Self {
        Self {
            state: state.state,
            connectivity: state.connectivity,
            networking_enabled: state.networking_enabled,
            wireless_enabled: state.wireless_enabled,
            wireless_hardware_enabled: state.wireless_hardware_enabled,
            primary: state.primary.as_ref().map(primary),
            devices: state.devices.iter().map(device).collect(),
            active_connections: state.active.iter().map(active).collect(),
            saved_connections: state
                .connections
                .iter()
                .map(|c| saved(c, &state.active))
                .collect(),
            access_points: state.access_points.iter().map(access_point).collect(),
            secret_request: state.secret_requests.first().map(secret_request),
            queued_secret_requests: u32::try_from(state.secret_requests.len().saturating_sub(1))
                .unwrap_or(u32::MAX),
        }
    }
}

/// Switches networking on or off: off, NetworkManager disconnects everything and leaves every
/// device unmanaged, which is airplane mode for the whole computer; `networking-enabled` follows.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetNetworkingEnabled {
    /// Whether networking is on.
    pub enabled: bool,
}

/// Switches Wi-Fi on or off.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetWirelessEnabled {
    /// Whether Wi-Fi is on.
    pub enabled: bool,
}

/// Joins a Wi-Fi network with a device: its saved connection of that security if there is
/// one, else a new one with the password (empty for an open network, or to have NetworkManager
/// ask for it).
///
/// Its attempt (`connect-access-point-attempt`) ends when the connection is up or has failed. A
/// new network's connection is saved once it is up.
#[derive(Debug, Action)]
#[action(command, no_wait, target = (device_id, ssid), attempt)]
pub struct ConnectAccessPoint {
    /// The id of the Wi-Fi device to join with.
    pub device_id: String,
    /// The network's name.
    pub ssid: String,
    /// The security of the network as its row shows it (`NetworkAccessPoint.security`): the
    /// join takes the strongest access point of that name and security only, so an open
    /// twin that became the stronger doesn't take a protected network's place.
    pub security: Security,
    /// The password; empty for none.
    pub password: Secret,
}

impl ConnectAccessPoint {
    /// The password typed, `None` for an empty one.
    pub(crate) fn typed(password: Secret) -> Option<Secret> {
        (!password.is_empty()).then_some(password)
    }
}

/// Starts or takes down a saved connection, such as a VPN: `active` is whether it should be up.
/// A connection that is as asked already is done at once. Its attempt (`set-active-attempt`)
/// follows the connection until it is up or down, also when NetworkManager starts it on its own
/// while a window watches.
#[derive(Debug, Action)]
#[action(setter, target = saved_connection_id, attempt)]
pub struct SetActive {
    /// The saved connection's id.
    pub saved_connection_id: String,
    /// Whether it is up.
    pub active: bool,
}

/// Switches whether NetworkManager starts a saved connection by itself when it can, as
/// `NetworkSavedConnection.autoconnect` shows. Does nothing when the connection is as asked, or
/// isn't known. Only that setting changes, and the saved secrets, a Wi-Fi password among them,
/// stay. NetworkManager's refusal is logged at `warn`.
#[derive(Debug, Action)]
#[action(setter, target = saved_connection_id)]
pub struct SetAutoconnect {
    /// The saved connection's id.
    pub saved_connection_id: String,
    /// Whether it starts by itself.
    pub autoconnect: bool,
}

/// Disconnects a device; it stays disconnected until a connection is started on it.
#[derive(Debug, Action)]
#[action(command)]
pub struct DisconnectDevice {
    /// The device's id.
    pub device_id: String,
}

/// Deletes a saved connection.
#[derive(Debug, Action)]
#[action(command)]
pub struct Forget {
    /// The saved connection's id.
    pub saved_connection_id: String,
}

/// Asks every Wi-Fi device to scan as soon as 10 s have passed since the last request.
#[derive(Debug, Action)]
#[action(command)]
pub struct Rescan;

/// Answers the request `secret-request-id` names with a value for each of its `fields`, in
/// their order; the connection continues. Does nothing unless that request waits, the number
/// of values is the number of fields and none is empty. The values aren't kept, logged, or put
/// in any state: clear the fields that held them.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct AnswerSecretRequest {
    /// The request's id.
    pub secret_request_id: String,
    /// The values, in the order of the request's `fields`.
    pub values: Vec<Secret>,
}

/// Cancels the request `secret-request-id` names: NetworkManager learns that the user refused
/// and fails the connection.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct CancelSecretRequest {
    /// The request's id.
    pub secret_request_id: String,
}

/// The number a request id names; 0, which no request has, for text that isn't one.
pub(crate) fn request_number(request_id: &str) -> u64 {
    request_id.parse().unwrap_or(0)
}

/// The traffic through the device `device-id` names, the `id` of a `Network.devices` row (its
/// interface name, such as `wlan0`).
///
/// The counters are sampled once a second, at every whole second of the wall clock, while a
/// binding asks, and not at all otherwise: `known` is false until the second sample. A device
/// that isn't in `Network.devices` stays unknown, and the log says so.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = NetworkTraffic)]
pub struct Traffic {
    /// The device's `id`.
    pub device_id: String,
}

/// Makes the shell NetworkManager's secret agent while it exists: a connection that needs a
/// secret NetworkManager doesn't hold shows in `Network.secret-request`. Place it with the
/// dialog that shows them.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct NetworkSecretAgent;

fn secret_request(request: &SecretRequest) -> NetworkSecretRequest {
    NetworkSecretRequest {
        id: request.id.to_string(),
        connection: NetworkConnectionRef {
            id: request.connection.uuid.0.clone(),
            name: request.connection.id.clone(),
        },
        setting: request.setting.clone(),
        reason: request.reason,
        fields: request.fields.iter().map(secret_field).collect(),
    }
}

fn secret_field(field: &SecretField) -> NetworkSecretField {
    NetworkSecretField {
        id: field.key.clone(),
        label: field.label.clone(),
        secret: field.secret,
    }
}

fn addresses(addresses: &[Address]) -> Vec<NetworkAddress> {
    addresses
        .iter()
        .map(|address| NetworkAddress {
            address: address.address.to_string(),
            prefix: address.prefix,
        })
        .collect()
}

/// The access point's id in `Network.access-points`: interface names can't hold a `/`, so the
/// first one ends the device.
fn access_point_id(access_point: &AccessPoint) -> String {
    format!("{}/{}", access_point.device, access_point.ssid)
}

fn access_point(access_point: &AccessPoint) -> NetworkAccessPoint {
    NetworkAccessPoint {
        id: access_point_id(access_point),
        device_id: access_point.device.0.clone(),
        ssid: access_point.ssid.clone(),
        strength: f64::from(access_point.strength.min(100)) / 100.0,
        security: access_point.security,
        band: access_point.band,
        active: access_point.active,
        saved: access_point.saved,
    }
}

/// A rate as the library's `float`.
#[expect(
    clippy::cast_precision_loss,
    reason = "a rate shown to a person: rounding beyond 2^53 bytes per second doesn't matter"
)]
pub(crate) fn rate(bytes_per_second: u64) -> f64 {
    bytes_per_second as f64
}

fn device(device: &Device) -> NetworkDevice {
    NetworkDevice {
        id: device.interface.0.clone(),
        kind: device.kind,
        state: device.state,
        link_speed: device.link_speed,
        ipv4: addresses(&device.ipv4),
        ipv6: addresses(&device.ipv6),
        hw_address: device.hw_address.clone(),
        ipv4_gateway: device
            .ipv4_gateway
            .map_or_else(String::new, |gateway| gateway.to_string()),
        ipv6_gateway: device
            .ipv6_gateway
            .map_or_else(String::new, |gateway| gateway.to_string()),
        dns: device.dns.iter().map(ToString::to_string).collect(),
        connection: device
            .connection
            .as_ref()
            .map(|connection| NetworkConnectionRef {
                id: connection.uuid.0.clone(),
                name: connection.id.clone(),
            }),
        access_point: device.access_point.as_ref().map(access_point),
    }
}

fn active(active: &ActiveConnection) -> NetworkActiveConnection {
    NetworkActiveConnection {
        id: active.uuid.0.clone(),
        name: active.id.clone(),
        kind: active.kind,
        state: active.state,
        default_route: active.default_route,
        external: active.external,
        device_ids: active
            .devices
            .iter()
            .map(|device| device.0.clone())
            .collect(),
    }
}

fn saved(saved: &SavedConnection, active: &[ActiveConnection]) -> NetworkSavedConnection {
    NetworkSavedConnection {
        id: saved.uuid.0.clone(),
        name: saved.id.clone(),
        kind: saved.kind,
        autoconnect: saved.autoconnect,
        active: active
            .iter()
            .any(|a| a.uuid == saved.uuid && a.state == ActiveState::Activated),
    }
}

fn primary(primary: &Primary) -> NetworkPrimary {
    NetworkPrimary {
        id: primary.uuid.0.clone(),
        name: primary.id.clone(),
        kind: primary.kind,
        device_id: primary
            .interface
            .as_ref()
            .map(|interface| interface.0.clone()),
        access_point: primary.access_point.as_ref().map(access_point),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use atria_core::actor::ActionType as _;
    use atria_core::definition::{
        Answer, AnyQuery, Callback, Service as _, Value, check_generated,
    };
    use atria_test_support::Properties;

    use super::*;
    use crate::Network;
    use crate::state::{ConnectionRef, ConnectionUuid, InterfaceName};

    fn wlan() -> InterfaceName {
        InterfaceName("wlan0".into())
    }

    fn home() -> AccessPoint {
        AccessPoint {
            device: wlan(),
            ssid: "home/5G".into(),
            strength: 73,
            security: Security::Personal,
            band: Band::FiveGhz,
            active: true,
            saved: true,
        }
    }

    fn state() -> NetworkState {
        let uuid = ConnectionUuid("8f2d".into());
        NetworkState {
            state: GlobalState::ConnectedGlobal,
            connectivity: Connectivity::Full,
            networking_enabled: true,
            wireless_enabled: true,
            wireless_hardware_enabled: true,
            primary: Some(Primary {
                id: "home/5G".into(),
                uuid: uuid.clone(),
                kind: ConnectionKind::Wifi,
                interface: Some(wlan()),
                access_point: Some(home()),
            }),
            devices: vec![Device {
                interface: wlan(),
                kind: DeviceKind::Wifi,
                state: DeviceState::NeedsAuth,
                ipv4: vec![Address {
                    address: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
                    prefix: 24,
                }],
                ipv6: vec![Address {
                    address: IpAddr::V6(Ipv6Addr::LOCALHOST),
                    prefix: 128,
                }],
                hw_address: "AA:BB:CC:DD:EE:FF".into(),
                ipv4_gateway: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))),
                ipv6_gateway: None,
                dns: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))],
                connection: Some(ConnectionRef {
                    id: "home/5G".into(),
                    uuid: uuid.clone(),
                }),
                access_point: Some(home()),
                failure: Some(crate::state::NetworkFailureReason::NoSecrets),
                link_speed: Some(1000),
            }],
            active: vec![ActiveConnection {
                id: "home/5G".into(),
                uuid: uuid.clone(),
                kind: ConnectionKind::WireGuard,
                state: ActiveState::Deactivating,
                default_route: true,
                external: false,
                devices: vec![wlan()],
            }],
            connections: vec![SavedConnection {
                id: "home/5G".into(),
                uuid,
                kind: ConnectionKind::Vpn,
                autoconnect: true,
            }],
            access_points: vec![AccessPoint {
                security: Security::EnhancedOpen,
                band: Band::TwoGhz,
                ..home()
            }],
            secret_requests: vec![SecretRequest {
                id: 7,
                connection: ConnectionRef {
                    id: "home/5G".into(),
                    uuid: ConnectionUuid("8f2d".into()),
                },
                setting: "802-11-wireless-security".into(),
                reason: SecretReason::Rejected,
                fields: vec![SecretField {
                    key: "psk".into(),
                    label: "Password".into(),
                    secret: true,
                }],
            }],
        }
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Network::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_request_for_secrets_shows_its_connection_reason_and_fields() {
        let view = NetworkView::project(&state(), &());
        let request = view.secret_request.as_ref().unwrap();
        assert_eq!(request.id, "7");
        assert_eq!(
            (
                request.connection.id.as_str(),
                request.connection.name.as_str()
            ),
            ("8f2d", "home/5G")
        );
        assert_eq!(request.reason, SecretReason::Rejected);
        assert_eq!(request.fields.len(), 1);
        assert_eq!(request.fields[0].id, "psk");
        assert!(request.fields[0].secret);
    }

    #[test]
    fn the_secret_actions_carry_the_request_and_never_show_the_values() {
        let answer = AnswerSecretRequest::parse(
            &[Value::from("7"), Value::List(vec![Value::from("hunter2")])],
            None,
        )
        .unwrap();
        let shown = format!("{answer:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert_eq!(request_number(&answer.secret_request_id), 7);
        assert_eq!(
            answer.values.iter().map(Secret::expose).collect::<Vec<_>>(),
            ["hunter2"]
        );
        let cancel = CancelSecretRequest::parse(&[Value::from("oops")], None).unwrap();
        assert_eq!(request_number(&cancel.secret_request_id), 0);
        // an answer that waited through a restart would answer no request
        const { assert!(!AnswerSecretRequest::WAITS) };
    }

    #[test]
    fn a_devices_traffic_is_empty_until_the_service_answers() {
        let definition = Network::definition();
        let traffic = &definition.globals[0].queries[0];
        assert_eq!(traffic.name, "traffic");
        assert_eq!(traffic.attempt, None);
        assert_eq!(traffic.arguments[0].name, "device-id");
        assert_eq!(
            traffic.pending_value().field("rx-bytes-per-second"),
            Some(&Value::from(0.0))
        );
        assert_eq!(
            traffic.pending_value().field("known"),
            Some(&Value::Bool(false))
        );
        let answers: HashMap<AnyQuery, Answer> = HashMap::from([(
            AnyQuery::new(Traffic {
                device_id: "wlan0".into(),
            }),
            Answer::new(NetworkTraffic {
                known: true,
                rx_bytes_per_second: 1_000_000.0,
                tx_bytes_per_second: 250.0,
            }),
        )]);
        let known = traffic
            .answer(&[Value::from("wlan0")], 1.0, &answers)
            .unwrap()
            .unwrap()
            .to_value();
        assert_eq!(known.field("known"), Some(&Value::Bool(true)));
        assert_eq!(
            known.field("rx-bytes-per-second"),
            Some(&Value::from(1_000_000.0))
        );
        assert_eq!(
            known.field("tx-bytes-per-second"),
            Some(&Value::from(250.0))
        );
        assert!(
            traffic
                .answer(&[Value::from("eth0")], 1.0, &answers)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn access_points_are_identified_by_device_and_name_and_strength_is_a_fraction() {
        let row = access_point(&home());
        assert_eq!(row.id, "wlan0/home/5G");
        assert_eq!(row.strength, 0.73);
        let loud = AccessPoint {
            strength: 250,
            ..home()
        };
        assert_eq!(access_point(&loud).strength, 1.0);
    }

    #[test]
    fn a_connection_is_identified_by_its_uuid_with_its_name_beside_it() {
        let view = NetworkView::project(&state(), &());
        let connection = view.devices[0].connection.as_ref().unwrap();
        assert_eq!(
            (connection.id.as_str(), connection.name.as_str()),
            ("8f2d", "home/5G")
        );
        assert_eq!(view.active_connections[0].id, "8f2d");
        assert_eq!(view.active_connections[0].name, "home/5G");
        assert_eq!(view.saved_connections[0].id, "8f2d");
        assert_eq!(view.saved_connections[0].name, "home/5G");
        assert_eq!(view.primary.as_ref().unwrap().id, "8f2d");
    }

    #[test]
    fn a_saved_connection_is_active_only_while_its_connection_is_activated() {
        let mut state = state();
        let other = SavedConnection {
            id: "work".into(),
            uuid: ConnectionUuid("77aa".into()),
            kind: ConnectionKind::Vpn,
            autoconnect: false,
        };
        state.connections.push(other);
        let active = |state: &NetworkState| {
            NetworkView::project(state, &())
                .saved_connections
                .iter()
                .map(|c| c.active)
                .collect::<Vec<_>>()
        };
        for (next, expected) in [
            (ActiveState::Activated, [true, false]),
            (ActiveState::Activating, [false, false]),
            (ActiveState::Deactivating, [false, false]),
        ] {
            state.active[0].state = next;
            assert_eq!(active(&state), expected, "{next:?}");
        }
        state.active.clear();
        assert_eq!(active(&state), [false, false]);
    }

    #[test]
    fn a_link_speed_and_a_primary_interface_are_known_only_when_there_is_one() {
        let mut state = state();
        let full = NetworkView::project(&state, &());
        assert_eq!(full.devices[0].link_speed, Some(1000));
        assert_eq!(
            full.primary.as_ref().unwrap().device_id.as_deref(),
            Some("wlan0")
        );
        state.devices[0].link_speed = None;
        state.primary.as_mut().unwrap().interface = None;
        let bare = NetworkView::project(&state, &());
        assert_eq!(bare.devices[0].link_speed, None);
        assert_eq!(bare.primary.as_ref().unwrap().device_id, None);
        let definition = Network::definition();
        let written = Properties::of(&definition.globals[0], Some(&state));
        assert_eq!(written.get("has-primary"), Some(&Value::Bool(true)));
        let primary = written.get("primary").unwrap();
        assert_eq!(primary.field("has-device-id"), Some(&Value::Bool(false)));
    }

    #[test]
    fn an_empty_password_is_none() {
        assert!(ConnectAccessPoint::typed(Secret::from("")).is_none());
        let typed = ConnectAccessPoint::typed(Secret::from("secret"));
        assert_eq!(typed.as_ref().map(Secret::expose), Some("secret"));
    }

    #[test]
    fn the_actions_take_their_callbacks_arguments() {
        let id = || Value::from("id");
        let join = ConnectAccessPoint::parse(
            &[
                Value::from("wlan0"),
                Value::from("home"),
                Value::variant("NetworkSecurity", "personal"),
                Value::from("hunter2"),
            ],
            None,
        )
        .unwrap();
        assert_eq!(
            (join.device_id.as_str(), join.ssid.as_str(), join.security),
            ("wlan0", "home", Security::Personal)
        );
        assert!(!format!("{join:?}").contains("hunter2"));
        assert!(
            SetWirelessEnabled::parse(&[Value::Bool(true)], None)
                .unwrap()
                .enabled
        );
        let set = SetActive::parse(&[id(), Value::Bool(false)], None).unwrap();
        assert_eq!(
            (set.saved_connection_id.as_str(), set.active),
            ("id", false)
        );
        assert_eq!(
            DisconnectDevice::parse(&[id()], None).unwrap().device_id,
            "id"
        );
        assert_eq!(
            Forget::parse(&[id()], None).unwrap().saved_connection_id,
            "id"
        );
        assert!(Rescan::parse(&[], None).is_ok());
    }
}
