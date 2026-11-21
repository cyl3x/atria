//! What the service has read of NetworkManager: which objects it wants given what it has (the
//! manager lists devices, a device names its IP configurations, and so on), the lookups actions
//! need, and the published state made of it. Reading is the run's.

use std::collections::{BTreeMap, BTreeSet};

use crate::objects::{self, Object, Path, Read};
use crate::state::{
    AccessPoint, ActiveConnection, ActiveState, Band, ConnectionRef, ConnectionUuid, Device,
    DeviceKind, InterfaceName, NetworkFailureReason, NetworkState, Primary, Rates, SavedConnection,
    Security,
};

#[derive(Debug, Default)]
pub(crate) struct Store {
    objects: BTreeMap<Object, Read>,
    /// The profiles of new networks whose first activation hasn't ended: they live in
    /// NetworkManager's memory only, so they don't count as saved, and a join retried with
    /// another password makes a new one.
    pub(crate) unsaved: BTreeSet<Path>,
}

impl Store {
    /// Every object the state is made of: the manager and the saved connections' list, and what
    /// they lead to. A Wi-Fi device's access points only with `access_points`; its current one
    /// always.
    pub(crate) fn wanted(&self, access_points: bool) -> BTreeSet<Object> {
        let mut wanted = BTreeSet::from([Object::Manager, Object::Settings]);
        if let Some(manager) = self.manager() {
            let active = manager.active.iter().chain(&manager.primary);
            wanted.extend(active.cloned().map(Object::Active));
            for path in &manager.devices {
                wanted.insert(Object::Device(path.clone()));
                let Some(device) = self.device(path) else {
                    continue;
                };
                if device.kind.is_none() {
                    continue;
                }
                wanted.extend(device.ip4.iter().cloned().map(Object::Ip4));
                wanted.extend(device.ip6.iter().cloned().map(Object::Ip6));
                if device.kind == Some(DeviceKind::Ethernet) {
                    wanted.insert(Object::Wired(path.clone()));
                }
                if device.kind != Some(DeviceKind::Wifi) {
                    continue;
                }
                wanted.insert(Object::Wireless(path.clone()));
                if let Some(wireless) = self.wireless(path) {
                    let current = wireless.active_access_point.iter();
                    wanted.extend(current.cloned().map(Object::AccessPoint));
                    if access_points {
                        let all = wireless.access_points.iter();
                        wanted.extend(all.cloned().map(Object::AccessPoint));
                    }
                }
            }
        }
        if let Some(saved) = self.settings() {
            wanted.extend(saved.iter().cloned().map(Object::Connection));
        }
        wanted
    }

    /// Whether the manager object has been read.
    pub(crate) fn has_manager(&self) -> bool {
        self.manager().is_some()
    }

    pub(crate) fn contains(&self, object: &Object) -> bool {
        self.objects.contains_key(object)
    }

    pub(crate) fn insert(&mut self, object: Object, read: Read) {
        self.objects.insert(object, read);
    }

    pub(crate) fn remove(&mut self, object: &Object) {
        self.objects.remove(object);
    }

    /// Forgets every object that isn't `wanted`.
    pub(crate) fn retain(&mut self, wanted: &BTreeSet<Object>) {
        self.objects.retain(|object, _| wanted.contains(object));
    }

    /// The Wi-Fi device with this interface name.
    pub(crate) fn wifi_device(&self, interface: &InterfaceName) -> Option<&Path> {
        self.manager()?.devices.iter().find(|path| {
            self.device(path).is_some_and(|device| {
                device.kind == Some(DeviceKind::Wifi) && device.interface == interface.0
            })
        })
    }

    /// The device with this interface name, of any kind.
    pub(crate) fn device_path(&self, interface: &InterfaceName) -> Option<&Path> {
        self.manager()?.devices.iter().find(|path| {
            self.device(path)
                .is_some_and(|device| device.interface == interface.0)
        })
    }

    /// Whether the manager lists a device with this interface name that the state shows:
    /// loopback isn't one.
    pub(crate) fn lists_device(&self, interface: &InterfaceName) -> bool {
        self.manager().is_some_and(|manager| {
            manager.devices.iter().any(|path| {
                self.device(path)
                    .is_some_and(|device| device.kind.is_some() && device.interface == interface.0)
            })
        })
    }

    /// Every Wi-Fi device whose wireless properties have been read.
    pub(crate) fn wifi_devices(&self) -> Vec<&Path> {
        self.manager().map_or_else(Vec::new, |manager| {
            manager
                .devices
                .iter()
                .filter(|path| self.wireless(path).is_some())
                .collect()
        })
    }

    /// A Wi-Fi device's access points, as far as they've been read.
    pub(crate) fn access_points_of(&self, device: &Path) -> Vec<(&Path, &objects::AccessPoint)> {
        self.wireless(device).map_or_else(Vec::new, |wireless| {
            wireless
                .access_points
                .iter()
                .filter_map(|path| Some((path, self.access_point(path)?)))
                .collect()
        })
    }

    /// The access point paths a Wi-Fi device lists, read or not.
    pub(crate) fn access_point_paths(&self, device: &Path) -> &[Path] {
        self.wireless(device)
            .map_or(&[], |wireless| wireless.access_points.as_slice())
    }

    /// The saved connection with this UUID.
    pub(crate) fn saved_path(&self, uuid: &ConnectionUuid) -> Option<&Path> {
        self.settings()?
            .iter()
            .find(|path| self.saved(path).is_some_and(|saved| saved.uuid == uuid.0))
    }

    /// A saved Wi-Fi connection for the network named `ssid`, as the state shows names, whose
    /// key management takes `security`: an open twin's profile doesn't join a protected network.
    pub(crate) fn saved_wifi(&self, ssid: &str, security: Security) -> Option<&Path> {
        self.settings()?.iter().find(|path| {
            !self.unsaved.contains(*path)
                && self.saved(path).is_some_and(|saved| {
                    saved.security == security
                        && saved
                            .ssid
                            .as_deref()
                            .is_some_and(|saved| objects::display_ssid(saved) == ssid)
                })
        })
    }

    /// The active connections of the profile with this UUID.
    pub(crate) fn active_paths(&self, uuid: &ConnectionUuid) -> Vec<&Path> {
        self.manager().map_or_else(Vec::new, |manager| {
            manager
                .active
                .iter()
                .filter(|path| {
                    self.active(path)
                        .is_some_and(|active| active.uuid == uuid.0)
                })
                .collect()
        })
    }

    /// Whether the profile with this UUID is active or on its way up.
    pub(crate) fn is_up_or_coming_up(&self, uuid: &ConnectionUuid) -> bool {
        self.active_paths(uuid).into_iter().any(|path| {
            matches!(
                self.active_state(path),
                Some(ActiveState::Activated | ActiveState::Activating)
            )
        })
    }

    /// The active connections on their way up, with their profiles' UUIDs.
    pub(crate) fn activating(&self) -> Vec<(Path, ConnectionUuid)> {
        let Some(manager) = self.manager() else {
            return Vec::new();
        };
        manager
            .active
            .iter()
            .filter_map(|path| {
                let active = self.active(path)?;
                (active.state == ActiveState::Activating)
                    .then(|| (path.clone(), ConnectionUuid(active.uuid.clone())))
            })
            .collect()
    }

    /// Why the failed device among the active connection `path`'s devices failed, when one has.
    pub(crate) fn failure_of(&self, path: &Path) -> Option<NetworkFailureReason> {
        self.active(path)?
            .devices
            .iter()
            .find_map(|device| self.device(device)?.failure)
    }

    /// The rates of the published devices, in their order, from the rates of every interface the
    /// kernel counts: a device's are its data interface's, published under the device's id.
    pub(crate) fn traffic(&self, rates: &[Rates]) -> Vec<Rates> {
        let Some(manager) = self.manager() else {
            return Vec::new();
        };
        manager
            .devices
            .iter()
            .filter_map(|path| {
                let device = self.device(path)?;
                device.kind?;
                let counted = if device.ip_interface.is_empty() {
                    &device.interface
                } else {
                    &device.ip_interface
                };
                let found = rates.iter().find(|rates| rates.interface.0 == *counted)?;
                Some(Rates {
                    interface: InterfaceName(device.interface.clone()),
                    ..found.clone()
                })
            })
            .collect()
    }

    /// The published state. Access points only with `access_points`.
    pub(crate) fn snapshot(&self, access_points: bool) -> NetworkState {
        let Some(manager) = self.manager() else {
            return NetworkState::default();
        };
        let devices: Vec<Device> = manager
            .devices
            .iter()
            .filter_map(|path| self.published_device(path))
            .collect();
        let mut connections: Vec<SavedConnection> = self
            .settings()
            .unwrap_or_default()
            .iter()
            .filter_map(|path| {
                let saved = self.saved(path)?;
                Some(SavedConnection {
                    id: saved.id.clone(),
                    uuid: ConnectionUuid(saved.uuid.clone()),
                    kind: saved.kind?,
                    autoconnect: saved.autoconnect,
                })
            })
            .collect();
        connections.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.uuid.cmp(&b.uuid)));
        NetworkState {
            state: manager.state,
            connectivity: manager.connectivity,
            networking_enabled: manager.networking_enabled,
            wireless_enabled: manager.wireless_enabled,
            wireless_hardware_enabled: manager.wireless_hardware_enabled,
            primary: manager.primary.as_ref().and_then(|path| self.primary(path)),
            devices,
            active: manager
                .active
                .iter()
                .filter_map(|path| self.published_active(path))
                .collect(),
            connections,
            access_points: if access_points {
                self.networks()
            } else {
                Vec::new()
            },
            secret_requests: Vec::new(),
        }
    }

    fn published_device(&self, path: &Path) -> Option<Device> {
        let device = self.device(path)?;
        let kind = device.kind?;
        let ip = |config: Option<&Path>, pick: fn(Path) -> Object| {
            config
                .and_then(|config| match self.objects.get(&pick(config.clone())) {
                    Some(Read::Ip(ip)) => Some(ip.clone()),
                    _ => None,
                })
                .unwrap_or_default()
        };
        let (ip4, ip6) = (
            ip(device.ip4.as_ref(), Object::Ip4),
            ip(device.ip6.as_ref(), Object::Ip6),
        );
        Some(Device {
            interface: InterfaceName(device.interface.clone()),
            kind,
            state: device.state,
            ipv4: ip4.addresses,
            ipv6: ip6.addresses,
            hw_address: device.hw_address.clone(),
            ipv4_gateway: ip4.gateway,
            ipv6_gateway: ip6.gateway,
            dns: ip4.dns.into_iter().chain(ip6.dns).collect(),
            connection: device
                .active
                .as_ref()
                .and_then(|active| self.active(active))
                .map(|active| ConnectionRef {
                    id: active.id.clone(),
                    uuid: ConnectionUuid(active.uuid.clone()),
                }),
            access_point: self.current_access_point(path),
            failure: device.failure,
            link_speed: self
                .wired(path)
                .map(|wired| wired.speed)
                .filter(|&speed| speed > 0),
        })
    }

    fn published_active(&self, path: &Path) -> Option<ActiveConnection> {
        let active = self.active(path)?;
        Some(ActiveConnection {
            id: active.id.clone(),
            uuid: ConnectionUuid(active.uuid.clone()),
            kind: active.kind?,
            state: active.state,
            default_route: active.default_route,
            external: active.external,
            devices: active
                .devices
                .iter()
                .filter_map(|device| Some(InterfaceName(self.device(device)?.interface.clone())))
                .collect(),
        })
    }

    fn primary(&self, path: &Path) -> Option<Primary> {
        let active = self.active(path)?;
        let device = active.devices.first();
        Some(Primary {
            id: active.id.clone(),
            uuid: ConnectionUuid(active.uuid.clone()),
            kind: active.kind?,
            interface: device
                .and_then(|device| self.device(device))
                .map(|device| InterfaceName(device.interface.clone())),
            access_point: device.and_then(|device| self.current_access_point(device)),
        })
    }

    /// The access point a Wi-Fi device is associated with.
    fn current_access_point(&self, device: &Path) -> Option<AccessPoint> {
        let interface = &self.device(device)?.interface;
        let path = self.wireless(device)?.active_access_point.as_ref()?;
        Some(self.published_access_point(interface, self.access_point(path)?, true))
    }

    fn published_access_point(
        &self,
        interface: &str,
        access_point: &objects::AccessPoint,
        active: bool,
    ) -> AccessPoint {
        let ssid = objects::display_ssid(&access_point.ssid);
        AccessPoint {
            device: InterfaceName(interface.to_owned()),
            saved: self.saved_wifi(&ssid, access_point.security).is_some(),
            ssid,
            strength: access_point.strength,
            security: access_point.security,
            band: Band::from_mhz(access_point.frequency),
            active,
        }
    }

    /// The networks every Wi-Fi device sees: per device, one entry per name, the associated access
    /// point or else the strongest. The associated ones come first, then by strength.
    fn networks(&self) -> Vec<AccessPoint> {
        let mut networks = Vec::new();
        for device in self.wifi_devices() {
            let Some(interface) = self.device(device).map(|device| &device.interface) else {
                continue;
            };
            let current = self
                .wireless(device)
                .and_then(|wireless| wireless.active_access_point.as_ref());
            let mut by_name: BTreeMap<&[u8], (&objects::AccessPoint, bool)> = BTreeMap::new();
            for (path, access_point) in self.access_points_of(device) {
                if access_point.ssid.is_empty() {
                    continue;
                }
                let active = current == Some(path);
                let better = |(kept, kept_active): &(&objects::AccessPoint, bool)| {
                    active || (!kept_active && access_point.strength > kept.strength)
                };
                let entry = by_name.entry(&access_point.ssid);
                match entry {
                    std::collections::btree_map::Entry::Vacant(vacant) => {
                        vacant.insert((access_point, active));
                    }
                    std::collections::btree_map::Entry::Occupied(mut occupied) => {
                        if better(occupied.get()) {
                            occupied.insert((access_point, active));
                        }
                    }
                }
            }
            networks.extend(by_name.into_values().map(|(access_point, active)| {
                self.published_access_point(interface, access_point, active)
            }));
        }
        networks.sort_by(|a, b| {
            b.active
                .cmp(&a.active)
                .then_with(|| b.strength.cmp(&a.strength))
                .then_with(|| a.ssid.cmp(&b.ssid))
                .then_with(|| a.device.cmp(&b.device))
        });
        networks
    }

    fn manager(&self) -> Option<&objects::Manager> {
        match self.objects.get(&Object::Manager) {
            Some(Read::Manager(manager)) => Some(manager),
            _ => None,
        }
    }

    fn settings(&self) -> Option<&[Path]> {
        match self.objects.get(&Object::Settings) {
            Some(Read::Settings(saved)) => Some(saved),
            _ => None,
        }
    }

    fn device(&self, path: &Path) -> Option<&objects::Device> {
        match self.objects.get(&Object::Device(path.clone())) {
            Some(Read::Device(device)) => Some(device),
            _ => None,
        }
    }

    fn wired(&self, path: &Path) -> Option<&objects::Wired> {
        match self.objects.get(&Object::Wired(path.clone())) {
            Some(Read::Wired(wired)) => Some(wired),
            _ => None,
        }
    }

    fn wireless(&self, path: &Path) -> Option<&objects::Wireless> {
        match self.objects.get(&Object::Wireless(path.clone())) {
            Some(Read::Wireless(wireless)) => Some(wireless),
            _ => None,
        }
    }

    pub(crate) fn access_point(&self, path: &Path) -> Option<&objects::AccessPoint> {
        match self.objects.get(&Object::AccessPoint(path.clone())) {
            Some(Read::AccessPoint(access_point)) => Some(access_point),
            _ => None,
        }
    }

    /// How far the active connection at `path` is up; `None` while it isn't read, which is before
    /// the manager lists it and after it has left the list.
    pub(crate) fn active_state(&self, path: &Path) -> Option<ActiveState> {
        self.active(path).map(|active| active.state)
    }

    fn active(&self, path: &Path) -> Option<&objects::Active> {
        match self.objects.get(&Object::Active(path.clone())) {
            Some(Read::Active(active)) => Some(active),
            _ => None,
        }
    }

    fn saved(&self, path: &Path) -> Option<&objects::Saved> {
        match self.objects.get(&Object::Connection(path.clone())) {
            Some(Read::Connection(saved)) => Some(saved),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{
        ActiveState, ConnectionKind, Connectivity, DeviceState, GlobalState, Security,
    };

    use super::*;

    fn path(path: &str) -> Path {
        Path::try_from(path.to_owned()).unwrap()
    }

    fn access_point(ssid: &str, strength: u8, frequency: u32) -> Read {
        Read::AccessPoint(objects::AccessPoint {
            ssid: ssid.as_bytes().to_vec(),
            strength,
            frequency,
            security: Security::Personal,
            sae_only: false,
        })
    }

    /// A laptop with loopback, a wired and a Wi-Fi device, the Wi-Fi connected and primary, and a
    /// saved VPN.
    fn laptop() -> Store {
        let mut store = Store::default();
        store.insert(
            Object::Manager,
            Read::Manager(objects::Manager {
                state: GlobalState::ConnectedGlobal,
                connectivity: Connectivity::Full,
                networking_enabled: true,
                wireless_enabled: true,
                wireless_hardware_enabled: true,
                primary: Some(path("/a/1")),
                devices: vec![path("/d/lo"), path("/d/eth"), path("/d/wifi")],
                active: vec![path("/a/lo"), path("/a/1")],
            }),
        );
        store.insert(
            Object::Settings,
            Read::Settings(vec![path("/s/home"), path("/s/vpn"), path("/s/lo")]),
        );
        let wired = Some(DeviceKind::Ethernet);
        let devices = [
            (
                "/d/lo",
                device(
                    "lo",
                    None,
                    DeviceState::Unmanaged,
                    Some("/ip/lo"),
                    Some("/a/lo"),
                ),
            ),
            (
                "/d/eth",
                device("enp3s0", wired, DeviceState::Unavailable, None, None),
            ),
            (
                "/d/wifi",
                device(
                    "wlan0",
                    Some(DeviceKind::Wifi),
                    DeviceState::Connected,
                    Some("/ip/4"),
                    Some("/a/1"),
                ),
            ),
        ];
        for (at, device) in devices {
            store.insert(Object::Device(path(at)), device);
        }
        store.insert(
            Object::Ip4(path("/ip/4")),
            Read::Ip(objects::Ip {
                addresses: vec![crate::state::Address {
                    address: "192.168.1.20".parse().unwrap(),
                    prefix: 24,
                }],
                gateway: Some("192.168.1.1".parse().unwrap()),
                dns: vec!["192.168.1.1".parse().unwrap()],
            }),
        );
        store.insert(
            Object::Wireless(path("/d/wifi")),
            Read::Wireless(objects::Wireless {
                access_points: vec![path("/ap/1"), path("/ap/2"), path("/ap/3"), path("/ap/4")],
                active_access_point: Some(path("/ap/1")),
            }),
        );
        store.insert(
            Object::AccessPoint(path("/ap/1")),
            access_point("home", 40, 5180),
        );
        store.insert(
            Object::Active(path("/a/1")),
            active("home", Some(ConnectionKind::Wifi), "/d/wifi"),
        );
        store.insert(Object::Active(path("/a/lo")), active("lo", None, "/d/lo"));
        let saved_connections = [
            (
                "/s/home",
                saved("home", Some(ConnectionKind::Wifi), Some("home")),
            ),
            ("/s/vpn", saved("work", Some(ConnectionKind::Vpn), None)),
            ("/s/lo", saved("lo", None, None)),
        ];
        for (at, saved) in saved_connections {
            store.insert(Object::Connection(path(at)), saved);
        }
        store
    }

    fn device(
        interface: &str,
        kind: Option<DeviceKind>,
        state: DeviceState,
        ip4: Option<&str>,
        active: Option<&str>,
    ) -> Read {
        Read::Device(objects::Device {
            interface: interface.into(),
            hw_address: "AA:BB:CC:DD:EE:FF".into(),
            ip_interface: String::new(),
            kind,
            state,
            ip4: ip4.map(path),
            ip6: None,
            active: active.map(path),
            failure: None,
        })
    }

    fn active(id: &str, kind: Option<ConnectionKind>, device: &str) -> Read {
        Read::Active(objects::Active {
            id: id.into(),
            uuid: format!("u-{id}"),
            kind,
            state: ActiveState::Activated,
            default_route: kind.is_some(),
            external: kind.is_none(),
            devices: vec![path(device)],
        })
    }

    fn saved(id: &str, kind: Option<ConnectionKind>, ssid: Option<&str>) -> Read {
        Read::Connection(objects::Saved {
            id: id.into(),
            uuid: format!("u-{id}"),
            kind,
            autoconnect: true,
            ssid: ssid.map(|ssid| ssid.as_bytes().to_vec()),
            security: Security::Personal,
        })
    }

    fn with_access_points(mut store: Store) -> Store {
        store.insert(
            Object::AccessPoint(path("/ap/2")),
            access_point("home", 90, 2412),
        );
        store.insert(
            Object::AccessPoint(path("/ap/3")),
            access_point("cafe", 60, 2437),
        );
        store.insert(
            Object::AccessPoint(path("/ap/4")),
            access_point("", 99, 2462),
        );
        store
    }

    #[test]
    fn the_snapshot_leaves_out_loopback_and_reads_through_the_references() {
        let state = laptop().snapshot(false);
        let interfaces: Vec<_> = state
            .devices
            .iter()
            .map(|device| device.interface.0.as_str())
            .collect();
        assert_eq!(interfaces, ["enp3s0", "wlan0"]);
        let wifi = &state.devices[1];
        assert_eq!(wifi.ipv4.len(), 1);
        assert_eq!(
            wifi.connection,
            Some(ConnectionRef {
                id: "home".into(),
                uuid: ConnectionUuid("u-home".into())
            })
        );
        let current = wifi.access_point.as_ref().unwrap();
        assert_eq!(current.ssid, "home");
        assert!(current.active && current.saved);
        assert_eq!(current.band, Band::FiveGhz);

        assert_eq!(state.active.len(), 1);
        assert_eq!(state.active[0].devices, [InterfaceName("wlan0".into())]);
        let primary = state.primary.unwrap();
        assert_eq!(primary.uuid, ConnectionUuid("u-home".into()));
        assert_eq!(primary.interface, Some(InterfaceName("wlan0".into())));
        assert_eq!(primary.access_point.unwrap().strength, 40);

        let saved: Vec<_> = state
            .connections
            .iter()
            .map(|saved| saved.id.as_str())
            .collect();
        assert_eq!(saved, ["home", "work"]);
        assert_eq!(state.access_points, []);
    }

    #[test]
    fn networks_keep_the_associated_access_point_over_a_stronger_one_and_skip_hidden_ones() {
        let state = with_access_points(laptop()).snapshot(true);
        let networks: Vec<_> = state
            .access_points
            .iter()
            .map(|network| {
                (
                    network.ssid.as_str(),
                    network.strength,
                    network.active,
                    network.saved,
                )
            })
            .collect();
        assert_eq!(
            networks,
            [("home", 40, true, true), ("cafe", 60, false, false)]
        );
    }

    #[test]
    fn without_an_associated_one_the_strongest_access_point_of_a_name_is_shown() {
        let mut store = with_access_points(laptop());
        store.insert(
            Object::Wireless(path("/d/wifi")),
            Read::Wireless(objects::Wireless {
                access_points: vec![path("/ap/1"), path("/ap/2"), path("/ap/3")],
                active_access_point: None,
            }),
        );
        let state = store.snapshot(true);
        let networks: Vec<_> = state
            .access_points
            .iter()
            .map(|network| (network.ssid.as_str(), network.strength, network.band))
            .collect();
        assert_eq!(
            networks,
            [("home", 90, Band::TwoGhz), ("cafe", 60, Band::TwoGhz)]
        );
        assert_eq!(state.devices[1].access_point, None);
    }

    #[test]
    fn access_points_are_wanted_only_on_demand_except_the_current_one() {
        let store = laptop();
        let without = store.wanted(false);
        assert!(without.contains(&Object::AccessPoint(path("/ap/1"))));
        assert!(!without.contains(&Object::AccessPoint(path("/ap/2"))));
        let with = store.wanted(true);
        assert!(with.contains(&Object::AccessPoint(path("/ap/2"))));
        // loopback's configuration isn't read
        assert!(!with.contains(&Object::Ip4(path("/ip/lo"))));
        assert!(with.contains(&Object::Ip4(path("/ip/4"))));
        assert!(with.contains(&Object::Connection(path("/s/vpn"))));
        // only Wi-Fi devices have wireless properties, only wired ones a link
        assert!(!with.contains(&Object::Wireless(path("/d/eth"))));
        assert!(with.contains(&Object::Wired(path("/d/eth"))));
        assert!(!with.contains(&Object::Wired(path("/d/wifi"))));
    }

    #[test]
    fn a_link_speed_of_zero_is_unknown() {
        let mut store = laptop();
        let speed = |store: &Store| store.snapshot(false).devices[0].link_speed;
        assert_eq!(speed(&store), None);
        store.insert(
            Object::Wired(path("/d/eth")),
            Read::Wired(objects::Wired { speed: 0 }),
        );
        assert_eq!(speed(&store), None);
        store.insert(
            Object::Wired(path("/d/eth")),
            Read::Wired(objects::Wired { speed: 1000 }),
        );
        assert_eq!(speed(&store), Some(1000));
    }

    fn rates(interface: &str, rx: u64) -> Rates {
        Rates {
            interface: InterfaceName(interface.into()),
            rx_bytes_per_second: rx,
            tx_bytes_per_second: 0,
        }
    }

    #[test]
    fn traffic_is_published_for_the_devices_in_their_order() {
        let traffic = laptop().traffic(&[
            rates("lo", 1),
            rates("wlan0", 2),
            rates("enp3s0", 3),
            rates("docker0", 4),
        ]);
        assert_eq!(traffic, [rates("enp3s0", 3), rates("wlan0", 2)]);
    }

    #[test]
    fn a_devices_traffic_is_its_data_interfaces_under_its_own_id() {
        let mut store = laptop();
        // a phone over Bluetooth: NetworkManager names the device by its address
        if let Some(Read::Device(wifi)) = store.objects.get_mut(&Object::Device(path("/d/wifi"))) {
            wifi.ip_interface = "bnep0".into();
        }
        let traffic = store.traffic(&[rates("wlan0", 2), rates("bnep0", 5)]);
        assert_eq!(traffic, [rates("wlan0", 5)]);
    }

    #[test]
    fn lookups_find_by_interface_uuid_and_name() {
        let store = laptop();
        assert_eq!(
            store.wifi_device(&InterfaceName("wlan0".into())),
            Some(&path("/d/wifi"))
        );
        assert_eq!(store.wifi_device(&InterfaceName("enp3s0".into())), None);
        assert_eq!(
            store.device_path(&InterfaceName("enp3s0".into())),
            Some(&path("/d/eth"))
        );
        assert_eq!(
            store.saved_path(&ConnectionUuid("u-work".into())),
            Some(&path("/s/vpn"))
        );
        assert_eq!(
            store.saved_wifi("home", Security::Personal),
            Some(&path("/s/home"))
        );
        assert_eq!(store.saved_wifi("cafe", Security::Personal), None);
        assert_eq!(
            store.active_paths(&ConnectionUuid("u-home".into())),
            [&path("/a/1")]
        );
    }

    #[test]
    fn a_saved_network_is_the_one_of_the_security_shown_and_not_a_pending_join() {
        let mut store = laptop();
        assert_eq!(
            store.saved_wifi("home", Security::Open),
            None,
            "an open twin"
        );
        let home = path("/s/home");
        store.unsaved.insert(home.clone());
        assert_eq!(store.saved_wifi("home", Security::Personal), None);
        let current = store.snapshot(false).devices[1].access_point.clone();
        assert!(
            !current.unwrap().saved,
            "a pending join's profile isn't saved"
        );
        store.unsaved.remove(&home);
        assert_eq!(store.saved_wifi("home", Security::Personal), Some(&home));
    }

    #[test]
    fn without_the_manager_the_state_is_empty() {
        assert_eq!(Store::default().snapshot(true), NetworkState::default());
        assert_eq!(Store::default().traffic(&[rates("wlan0", 1)]), []);
    }
}
