//! NetworkManager's objects as the service sees them: what an [`Object`] is, which of them the
//! mirror follows, and parsing what the mirror holds, or what a call returned, into plain data
//! ([`Read`]). Which objects are wanted, and the state made of them, are the store's.

use std::net::IpAddr;

use atria_core::{MAX_NAME_CHARS, bounded_line, bounded_line_lossy};
use atria_dbus::{Key, Mirror, Props};
use tracing::debug;
use zbus::names::UniqueName;
use zbus::{Connection, Message, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::dbus::{
    self, ACCESS_POINT, ACTIVE, DEVICE, Dict, IP4, IP6, MANAGER, NM_PATH, SETTINGS,
    SETTINGS_CONNECTION, WIRED, WIRELESS,
};
use crate::state::{
    ActiveState, Address, ConnectionKind, Connectivity, DeviceKind, DeviceState, GlobalState,
    KEY_MGMT_PSK, KEY_MGMT_SAE, NetworkFailureReason, Security,
};

/// An object path of NetworkManager's. Not zbus's `OwnedObjectPath`, which isn't `Ord`.
pub(crate) type Path = ObjectPath<'static>;

/// One thing the service reads: an interface of one of NetworkManager's objects.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Object {
    Manager,
    /// The list of saved connections, which `ListConnections` returns.
    Settings,
    Device(Path),
    Wireless(Path),
    /// A wired device's link.
    Wired(Path),
    Ip4(Path),
    Ip6(Path),
    Active(Path),
    AccessPoint(Path),
    /// A saved connection's settings, which `GetSettings` returns.
    Connection(Path),
}

impl Object {
    /// The object and interface the mirror follows for it; `None` for the two the service reads
    /// with calls, because their results aren't properties.
    pub(crate) fn followed(&self) -> Option<(OwnedObjectPath, &'static str)> {
        let (path, interface) = match self {
            Self::Manager => (ObjectPath::from_static_str_unchecked(NM_PATH), MANAGER),
            Self::Device(path) => (path.clone(), DEVICE),
            Self::Wireless(path) => (path.clone(), WIRELESS),
            Self::Wired(path) => (path.clone(), WIRED),
            Self::Ip4(path) => (path.clone(), IP4),
            Self::Ip6(path) => (path.clone(), IP6),
            Self::Active(path) => (path.clone(), ACTIVE),
            Self::AccessPoint(path) => (path.clone(), ACCESS_POINT),
            Self::Settings | Self::Connection(_) => return None,
        };
        Some((path.into(), interface))
    }

    /// The object a mirror key is.
    pub(crate) fn from_key(key: &Key) -> Option<Self> {
        let path = || key.path.clone().into_inner();
        match key.interface.as_str() {
            MANAGER => Some(Self::Manager),
            DEVICE => Some(Self::Device(path())),
            WIRELESS => Some(Self::Wireless(path())),
            WIRED => Some(Self::Wired(path())),
            IP4 => Some(Self::Ip4(path())),
            IP6 => Some(Self::Ip6(path())),
            ACTIVE => Some(Self::Active(path())),
            ACCESS_POINT => Some(Self::AccessPoint(path())),
            _ => None,
        }
    }
}

/// What reading an [`Object`] found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Read {
    Manager(Manager),
    Settings(Vec<Path>),
    Device(Device),
    Wireless(Wireless),
    Wired(Wired),
    Ip(Ip),
    Active(Active),
    AccessPoint(AccessPoint),
    Connection(Saved),
}

/// What an `IP4Config` or `IP6Config` holds of a device's configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Ip {
    pub(crate) addresses: Vec<Address>,
    /// `None` without one.
    pub(crate) gateway: Option<IpAddr>,
    pub(crate) dns: Vec<IpAddr>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Manager {
    pub(crate) state: GlobalState,
    pub(crate) connectivity: Connectivity,
    pub(crate) networking_enabled: bool,
    pub(crate) wireless_enabled: bool,
    pub(crate) wireless_hardware_enabled: bool,
    pub(crate) primary: Option<Path>,
    pub(crate) devices: Vec<Path>,
    pub(crate) active: Vec<Path>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Device {
    /// The control interface, which names the device.
    pub(crate) interface: String,
    /// Its MAC address as text; empty where it has none.
    pub(crate) hw_address: String,
    /// The data interface, which the kernel counts the traffic of: `wwan0` for a modem whose
    /// `interface` is `cdc-wdm0`, `bnep0` for a phone over Bluetooth. Empty until the device is
    /// activated.
    pub(crate) ip_interface: String,
    /// `None` for loopback.
    pub(crate) kind: Option<DeviceKind>,
    pub(crate) state: DeviceState,
    pub(crate) ip4: Option<Path>,
    pub(crate) ip6: Option<Path>,
    pub(crate) active: Option<Path>,
    /// Why it failed; `Some` only in the `Failed` state.
    pub(crate) failure: Option<NetworkFailureReason>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wired {
    /// In Mb/s; 0 while NetworkManager doesn't know.
    pub(crate) speed: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wireless {
    pub(crate) access_points: Vec<Path>,
    pub(crate) active_access_point: Option<Path>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AccessPoint {
    pub(crate) ssid: Vec<u8>,
    pub(crate) strength: u8,
    pub(crate) frequency: u32,
    pub(crate) security: Security,
    /// WPA3 only: joining it takes `sae` rather than `wpa-psk`.
    pub(crate) sae_only: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Active {
    pub(crate) id: String,
    pub(crate) uuid: String,
    /// `None` for loopback.
    pub(crate) kind: Option<ConnectionKind>,
    pub(crate) state: ActiveState,
    pub(crate) default_route: bool,
    pub(crate) external: bool,
    pub(crate) devices: Vec<Path>,
}

/// A saved connection; named so it doesn't shadow zbus's `Connection`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Saved {
    pub(crate) id: String,
    pub(crate) uuid: String,
    /// `None` for loopback.
    pub(crate) kind: Option<ConnectionKind>,
    pub(crate) autoconnect: bool,
    /// A Wi-Fi connection's network name.
    pub(crate) ssid: Option<Vec<u8>>,
    /// What a Wi-Fi connection's key management takes, as an access point's security says it.
    pub(crate) security: Security,
}

/// `NM_ACTIVATION_STATE_FLAG_EXTERNAL`: the connection describes configuration NetworkManager
/// found rather than made.
const EXTERNAL: u32 = 0x80;

/// What the mirror holds of `object`, parsed; `None` while it hasn't been read, and for the two
/// objects the service reads with calls.
pub(crate) fn mirrored(mirror: &Mirror, owner: &UniqueName<'_>, object: &Object) -> Option<Read> {
    let (path, interface) = object.followed()?;
    let props = mirror.get(owner, &path, interface)?;
    Some(match object {
        Object::Manager => Read::Manager(manager(props)),
        Object::Device(_) => Read::Device(device(props)),
        Object::Wireless(_) => Read::Wireless(wireless(props)),
        Object::Wired(_) => Read::Wired(wired(props)),
        Object::Ip4(_) => Read::Ip(ip4(props)),
        Object::Ip6(_) => Read::Ip(ip6(props)),
        Object::Active(_) => Read::Active(active(props)),
        Object::AccessPoint(_) => Read::AccessPoint(access_point(props)),
        Object::Settings | Object::Connection(_) => return None,
    })
}

/// Reads the saved connections' list or one saved connection's settings with a call; `None` for
/// any other object, which the mirror holds.
///
/// # Errors
///
/// zbus's error when the call fails: NetworkManager's error reply (the object is gone), or a
/// broken connection.
pub(crate) async fn read_saved(
    connection: &Connection,
    object: &Object,
) -> zbus::Result<Option<Read>> {
    match object {
        Object::Settings => {
            let listed = dbus::list_connections(connection).await?;
            Ok(Some(Read::Settings(
                listed
                    .into_iter()
                    .map(OwnedObjectPath::into_inner)
                    .collect(),
            )))
        }
        Object::Connection(path) => {
            let settings = dbus::get_settings(connection, path).await?;
            Ok(Some(Read::Connection(saved(settings))))
        }
        _ => Ok(None),
    }
}

/// The saved connection a signal of NetworkManager's says changed, or `None` for signals that
/// don't concern one: the mirror applies the properties' changes itself.
pub(crate) fn saved_changed(message: &Message) -> Option<Object> {
    let header = message.header();
    let interface = header.interface()?;
    let member = header.member()?;
    match (interface.as_str(), member.as_str()) {
        (SETTINGS, "NewConnection" | "ConnectionRemoved") => Some(Object::Settings),
        (SETTINGS_CONNECTION, "Updated") => Some(Object::Connection(header.path()?.to_owned())),
        _ => None,
    }
}

fn manager(props: &Props) -> Manager {
    Manager {
        state: GlobalState::from_nm(props.get("State").unwrap_or_default()),
        connectivity: Connectivity::from_nm(props.get("Connectivity").unwrap_or_default()),
        networking_enabled: props.get("NetworkingEnabled").unwrap_or_default(),
        wireless_enabled: props.get("WirelessEnabled").unwrap_or_default(),
        wireless_hardware_enabled: props.get("WirelessHardwareEnabled").unwrap_or_default(),
        primary: path(props, "PrimaryConnection"),
        devices: paths(props, "Devices"),
        active: paths(props, "ActiveConnections"),
    }
}

fn device(props: &Props) -> Device {
    let state = DeviceState::from_nm(props.get("State").unwrap_or_default());
    // StateReason is (new state, reason)
    let (_, reason) = props.get::<(u32, u32)>("StateReason").unwrap_or_default();
    Device {
        interface: props.get("Interface").unwrap_or_default(),
        hw_address: bounded_line(
            props.get::<String>("HwAddress").unwrap_or_default(),
            MAX_NAME_CHARS,
        ),
        ip_interface: props.get("IpInterface").unwrap_or_default(),
        kind: DeviceKind::from_nm(props.get("DeviceType").unwrap_or_default()),
        state,
        failure: (state == DeviceState::Failed).then(|| NetworkFailureReason::from_nm(reason)),
        ip4: path(props, "Ip4Config"),
        ip6: path(props, "Ip6Config"),
        active: path(props, "ActiveConnection"),
    }
}

fn wired(props: &Props) -> Wired {
    Wired {
        speed: props.get("Speed").unwrap_or_default(),
    }
}

fn wireless(props: &Props) -> Wireless {
    Wireless {
        access_points: paths(props, "AccessPoints"),
        active_access_point: path(props, "ActiveAccessPoint"),
    }
}

/// A network name as the state shows it: its bytes as lossy UTF-8, one bounded line without
/// control or bidirectional characters. Names are compared in this form, so a name the state
/// shows is the one a join asks for.
pub(crate) fn display_ssid(ssid: &[u8]) -> String {
    bounded_line_lossy(ssid, MAX_NAME_CHARS)
}

fn access_point(props: &Props) -> AccessPoint {
    access_point_of(
        props.get("Ssid").unwrap_or_default(),
        props.get::<u8>("Strength").unwrap_or_default(),
        props.get("Frequency").unwrap_or_default(),
        [
            props.get("Flags").unwrap_or_default(),
            props.get("WpaFlags").unwrap_or_default(),
            props.get("RsnFlags").unwrap_or_default(),
        ],
    )
}

/// An access point from its properties: `flags` are `Flags`, `WpaFlags` and `RsnFlags`.
fn access_point_of(ssid: Vec<u8>, strength: u8, frequency: u32, flags: [u32; 3]) -> AccessPoint {
    let [flags, wpa, rsn] = flags;
    AccessPoint {
        ssid,
        strength: strength.min(100),
        frequency,
        security: Security::from_nm(flags, wpa, rsn),
        sae_only: (wpa | rsn) & KEY_MGMT_SAE != 0 && (wpa | rsn) & KEY_MGMT_PSK == 0,
    }
}

/// Reads an access point with a call, for one the mirror doesn't follow.
///
/// # Errors
///
/// zbus's error when the call fails: NetworkManager's error reply (the object is gone), no answer
/// in time, or a broken connection.
pub(crate) async fn read_access_point(
    connection: &Connection,
    path: &Path,
) -> zbus::Result<AccessPoint> {
    let mut all = dbus::get_all(connection, path, ACCESS_POINT).await?;
    Ok(access_point_of(
        take(&mut all, "Ssid").unwrap_or_default(),
        take(&mut all, "Strength").unwrap_or_default(),
        take(&mut all, "Frequency").unwrap_or_default(),
        [
            take(&mut all, "Flags").unwrap_or_default(),
            take(&mut all, "WpaFlags").unwrap_or_default(),
            take(&mut all, "RsnFlags").unwrap_or_default(),
        ],
    ))
}

fn active(props: &Props) -> Active {
    let default4: bool = props.get("Default").unwrap_or_default();
    let default6: bool = props.get("Default6").unwrap_or_default();
    let flags: u32 = props.get("StateFlags").unwrap_or_default();
    Active {
        id: props.get("Id").unwrap_or_default(),
        uuid: props.get("Uuid").unwrap_or_default(),
        kind: ConnectionKind::from_nm(&props.get::<String>("Type").unwrap_or_default()),
        state: ActiveState::from_nm(props.get("State").unwrap_or_default()),
        default_route: default4 || default6,
        external: flags & EXTERNAL != 0,
        devices: paths(props, "Devices"),
    }
}

/// An `IP4Config`: its addresses, gateway and the servers of `NameserverData`, entries with an
/// `address`.
fn ip4(props: &Props) -> Ip {
    let servers: Vec<Dict> = props.get("NameserverData").unwrap_or_default();
    Ip {
        addresses: addresses(props),
        gateway: gateway(props),
        dns: servers
            .into_iter()
            .filter_map(|mut server| take::<String>(&mut server, "address")?.parse().ok())
            .collect(),
    }
}

/// An `IP6Config`: its addresses, gateway and `Nameservers`, which are 16 bytes each.
fn ip6(props: &Props) -> Ip {
    let servers: Vec<Vec<u8>> = props.get("Nameservers").unwrap_or_default();
    Ip {
        addresses: addresses(props),
        gateway: gateway(props),
        dns: servers
            .into_iter()
            .filter_map(|bytes| Some(IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?)))
            .collect(),
    }
}

/// The `Gateway` of an IP configuration; it is empty without one.
fn gateway(props: &Props) -> Option<IpAddr> {
    props.get::<String>("Gateway")?.parse().ok()
}

/// The addresses of an `IP4Config` or `IP6Config` from `AddressData`, a list of dictionaries with
/// `address` and `prefix`. An entry that doesn't parse is skipped.
fn addresses(props: &Props) -> Vec<Address> {
    let entries: Vec<Dict> = props.get("AddressData").unwrap_or_default();
    entries
        .into_iter()
        .filter_map(|mut entry| {
            let address = take::<String>(&mut entry, "address")?
                .parse::<IpAddr>()
                .ok()?;
            let prefix = u8::try_from(take::<u32>(&mut entry, "prefix")?).ok()?;
            let longest = if address.is_ipv4() { 32 } else { 128 };
            (prefix <= longest).then_some(Address { address, prefix })
        })
        .collect()
}

/// A saved connection from its settings. NetworkManager leaves out properties at their default,
/// so a missing `autoconnect` is on.
fn saved(mut settings: dbus::SettingsDict) -> Saved {
    let mut connection = settings.remove("connection").unwrap_or_default();
    let ssid = settings
        .remove("802-11-wireless")
        .and_then(|mut wireless| take(&mut wireless, "ssid"));
    let key_management: Option<String> = settings
        .remove("802-11-wireless-security")
        .and_then(|mut security| take(&mut security, "key-mgmt"));
    Saved {
        id: take(&mut connection, "id").unwrap_or_default(),
        uuid: take(&mut connection, "uuid").unwrap_or_default(),
        kind: ConnectionKind::from_nm(&take::<String>(&mut connection, "type").unwrap_or_default()),
        autoconnect: take(&mut connection, "autoconnect").unwrap_or(true),
        ssid,
        security: Security::from_key_management(key_management.as_deref()),
    }
}

/// Takes the entry `key` of a dictionary as a `T`. A missing entry and one of another type are
/// `None`.
fn take<T>(dict: &mut Dict, key: &str) -> Option<T>
where
    T: TryFrom<Variant<'static>>,
{
    let value: OwnedVariant = dict.remove(key)?;
    match T::try_from(Variant::from(value)) {
        Ok(value) => Some(value),
        Err(_wrong_type) => {
            debug!(key, "an entry of an unexpected type, taken as missing");
            None
        }
    }
}

/// An object path property, `None` when it's missing or `/`.
fn path(props: &Props, key: &str) -> Option<Path> {
    props
        .get::<OwnedObjectPath>(key)
        .map(OwnedObjectPath::into_inner)
        .filter(|path| path.as_str() != "/")
}

/// A property listing object paths, empty when it's missing.
fn paths(props: &Props, key: &str) -> Vec<Path> {
    props
        .get::<Vec<OwnedObjectPath>>(key)
        .unwrap_or_default()
        .into_iter()
        .map(OwnedObjectPath::into_inner)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zbus::{ObjectPath, OwnedVariant};

    use super::*;

    fn props<const N: usize>(entries: [(&str, Variant<'static>); N]) -> Dict {
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), OwnedVariant::try_from(value).unwrap()))
            .collect()
    }

    fn read_props<const N: usize>(entries: [(&str, Variant<'static>); N]) -> Props {
        Props::from_entries(entries)
    }

    fn object_path(path: &'static str) -> Variant<'static> {
        Variant::from(ObjectPath::from_static_str(path).unwrap())
    }

    fn path_list(paths: &[&'static str]) -> Variant<'static> {
        Variant::from(
            paths
                .iter()
                .map(|path| ObjectPath::from_static_str(path).unwrap())
                .collect::<Vec<_>>(),
        )
    }

    fn owned(path: &str) -> Path {
        Path::try_from(path.to_owned()).unwrap()
    }

    #[test]
    fn the_manager_reads_its_lists_and_takes_slash_as_no_primary() {
        let manager = manager(&read_props([
            ("State", Variant::from(70_u32)),
            ("Connectivity", Variant::from(4_u32)),
            ("NetworkingEnabled", Variant::from(true)),
            ("WirelessEnabled", Variant::from(false)),
            ("WirelessHardwareEnabled", Variant::from(true)),
            ("PrimaryConnection", object_path("/")),
            ("Devices", path_list(&["/d/1", "/d/2"])),
            ("ActiveConnections", path_list(&["/a/1"])),
        ]));
        assert_eq!(
            manager,
            Manager {
                state: GlobalState::ConnectedGlobal,
                connectivity: Connectivity::Full,
                networking_enabled: true,
                wireless_enabled: false,
                wireless_hardware_enabled: true,
                primary: None,
                devices: vec![owned("/d/1"), owned("/d/2")],
                active: vec![owned("/a/1")],
            }
        );
    }

    #[test]
    fn a_failed_device_carries_the_reason_of_its_state_change() {
        let failed = |reason: u32| {
            device(&read_props([
                ("State", Variant::from(120_u32)),
                ("StateReason", Variant::from((120_u32, reason))),
            ]))
        };
        assert_eq!(failed(7).failure, Some(NetworkFailureReason::NoSecrets));
        assert_eq!(failed(11).failure, Some(NetworkFailureReason::TimedOut));
        assert_eq!(failed(16).failure, Some(NetworkFailureReason::IpConfig));
        assert_eq!(failed(53).failure, Some(NetworkFailureReason::SsidNotFound));
        assert_eq!(failed(9999).failure, Some(NetworkFailureReason::Failed));
        let without = device(&read_props([("State", Variant::from(120_u32))]));
        assert_eq!(without.failure, Some(NetworkFailureReason::Failed));
        assert_eq!(without.ip_interface, "", "not activated");
        let connected = device(&read_props([
            ("State", Variant::from(100_u32)),
            ("StateReason", Variant::from((100_u32, 7_u32))),
        ]));
        assert_eq!(connected.failure, None);
    }

    #[test]
    fn a_wired_device_reads_its_speed() {
        assert_eq!(
            wired(&read_props([("Speed", Variant::from(2500_u32))])).speed,
            2500
        );
        assert_eq!(wired(&read_props([])).speed, 0);
    }

    #[test]
    fn missing_and_mistyped_properties_take_their_defaults() {
        let manager = manager(&read_props([
            ("State", Variant::from("connected")),
            ("Devices", Variant::from(7_u32)),
        ]));
        assert_eq!(manager.state, GlobalState::Unknown);
        assert_eq!(manager.devices, Vec::<Path>::new());
        assert!(!manager.networking_enabled);
    }

    #[test]
    fn addresses_keep_their_prefix_and_skip_what_doesnt_parse() {
        let entry = |address: &'static str, prefix: u32| {
            props([
                ("address", Variant::from(address)),
                ("prefix", Variant::from(prefix)),
            ])
        };
        let data = vec![
            entry("192.168.1.20", 24),
            entry("fe80::1", 64),
            entry("not an address", 24),
            entry("10.0.0.1", 33),
            props([("address", Variant::from("10.0.0.2"))]),
        ];
        let read = addresses(&read_props([("AddressData", Variant::from(data))]));
        assert_eq!(
            read,
            [
                Address {
                    address: "192.168.1.20".parse().unwrap(),
                    prefix: 24
                },
                Address {
                    address: "fe80::1".parse().unwrap(),
                    prefix: 64
                },
            ]
        );
    }

    #[test]
    fn gateways_and_name_servers_are_read_and_what_doesnt_parse_is_none() {
        let server = |address: &'static str| props([("address", Variant::from(address))]);
        let v4 = ip4(&read_props([
            ("Gateway", Variant::from("192.168.1.1")),
            (
                "NameserverData",
                Variant::from(vec![server("192.168.1.1"), server("nope")]),
            ),
        ]));
        assert_eq!(v4.gateway, Some("192.168.1.1".parse().unwrap()));
        assert_eq!(v4.dns, ["192.168.1.1".parse::<IpAddr>().unwrap()]);

        let mut cloudflare = vec![0x26, 0x06, 0x47, 0x00, 0x47, 0x00];
        cloudflare.extend([0; 9]);
        cloudflare.push(0x11);
        let v6 = ip6(&read_props([
            ("Gateway", Variant::from("")),
            (
                "Nameservers",
                Variant::from(vec![cloudflare, vec![1_u8, 2, 3]]),
            ),
        ]));
        assert_eq!(v6.gateway, None);
        assert_eq!(v6.dns, ["2606:4700:4700::11".parse::<IpAddr>().unwrap()]);
    }

    #[test]
    fn an_access_point_knows_whether_it_takes_sae() {
        let ap = |rsn: u32| {
            access_point(&read_props([
                ("Ssid", Variant::from(b"home".to_vec())),
                ("Strength", Variant::from(180_u8)),
                ("Flags", Variant::from(1_u32)),
                ("WpaFlags", Variant::from(0_u32)),
                ("RsnFlags", Variant::from(rsn)),
                ("Frequency", Variant::from(5180_u32)),
            ]))
        };
        let wpa3 = ap(0x400 | 0x8 | 0x80);
        assert_eq!(wpa3.ssid, b"home");
        assert_eq!(wpa3.strength, 100);
        assert_eq!(wpa3.security, Security::Personal);
        assert!(wpa3.sae_only);
        let transition = ap(0x400 | 0x100 | 0x8);
        assert_eq!(transition.security, Security::Personal);
        assert!(!transition.sae_only);
        assert!(!ap(0x800).sae_only);
    }

    #[test]
    fn active_connections_combine_both_default_routes_and_read_the_external_flag() {
        let read = active(&read_props([
            ("Id", Variant::from("docker0")),
            ("Uuid", Variant::from("1234")),
            ("Type", Variant::from("bridge")),
            ("State", Variant::from(2_u32)),
            ("Default", Variant::from(false)),
            ("Default6", Variant::from(true)),
            ("StateFlags", Variant::from(0x80_u32 | 0x4)),
            ("Devices", path_list(&["/d/7"])),
        ]));
        assert_eq!(
            read,
            Active {
                id: "docker0".into(),
                uuid: "1234".into(),
                kind: Some(ConnectionKind::Other),
                state: ActiveState::Activated,
                default_route: true,
                external: true,
                devices: vec![owned("/d/7")],
            }
        );
    }

    #[test]
    fn a_saved_connection_without_autoconnect_connects_on_its_own() {
        let mut settings: dbus::SettingsDict = HashMap::new();
        settings.insert(
            "connection".into(),
            props([
                ("id", Variant::from("home")),
                ("uuid", Variant::from("abcd")),
                ("type", Variant::from("802-11-wireless")),
            ]),
        );
        settings.insert(
            "802-11-wireless".into(),
            props([("ssid", Variant::from(b"home".to_vec()))]),
        );
        let read = saved(settings.clone());
        assert_eq!(
            read,
            Saved {
                id: "home".into(),
                uuid: "abcd".into(),
                kind: Some(ConnectionKind::Wifi),
                autoconnect: true,
                ssid: Some(b"home".to_vec()),
                security: Security::Open,
            }
        );

        settings
            .get_mut("connection")
            .unwrap()
            .insert("autoconnect".into(), OwnedVariant::from(false));
        assert!(!saved(settings).autoconnect);
    }

    #[test]
    fn a_saved_wifi_connection_reads_its_security_from_its_key_management() {
        let security = |key_management: Option<&'static str>| {
            let mut settings: dbus::SettingsDict = HashMap::new();
            settings.insert(
                "connection".into(),
                props([("type", Variant::from("802-11-wireless"))]),
            );
            if let Some(key_management) = key_management {
                settings.insert(
                    "802-11-wireless-security".into(),
                    props([("key-mgmt", Variant::from(key_management))]),
                );
            }
            saved(settings).security
        };
        assert_eq!(security(None), Security::Open);
        assert_eq!(security(Some("owe")), Security::EnhancedOpen);
        assert_eq!(security(Some("wpa-psk")), Security::Personal);
        assert_eq!(security(Some("sae")), Security::Personal);
        assert_eq!(security(Some("wpa-eap")), Security::Enterprise);
        assert_eq!(security(Some("wpa-eap-suite-b-192")), Security::Enterprise);
        assert_eq!(security(Some("none")), Security::Wep);
        assert_eq!(security(Some("ieee8021x")), Security::Wep);
    }

    #[test]
    fn a_device_names_its_data_interface() {
        let modem = device(&read_props([
            ("Interface", Variant::from("cdc-wdm0")),
            ("IpInterface", Variant::from("wwan0")),
        ]));
        assert_eq!(
            (modem.interface.as_str(), modem.ip_interface.as_str()),
            ("cdc-wdm0", "wwan0")
        );
    }

    #[test]
    fn a_vpn_has_no_ssid() {
        let mut settings: dbus::SettingsDict = HashMap::new();
        settings.insert(
            "connection".into(),
            props([
                ("id", Variant::from("work")),
                ("uuid", Variant::from("ef01")),
                ("type", Variant::from("vpn")),
                ("autoconnect", Variant::from(false)),
            ]),
        );
        let read = saved(settings);
        assert_eq!(read.kind, Some(ConnectionKind::Vpn));
        assert_eq!(read.ssid, None);
        assert!(!read.autoconnect);
    }

    #[test]
    fn a_network_name_is_one_bounded_clean_line() {
        assert_eq!(display_ssid(b"home"), "home");
        assert_eq!(
            display_ssid("Caf\u{e9}\u{202e}\nWiFi".as_bytes()),
            "Caf\u{e9} WiFi"
        );
        assert_eq!(display_ssid(b"caf\xe9"), "caf\u{fffd}");
        assert_eq!(display_ssid(&[b'x'; 5000]).len(), MAX_NAME_CHARS);
    }
}
