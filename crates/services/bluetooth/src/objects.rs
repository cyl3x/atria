//! What the service shows of BlueZ's objects, read from the mirror's properties: each adapter,
//! device, and battery, and the state built from them. The mirror holds only the properties
//! [`Interface::shown`] lists, so what isn't shown never gets here.

use std::collections::{HashMap, HashSet};

use atria_core::{MAX_NAME_CHARS, bounded_line};
use atria_dbus::{Mirror, Props};
use zbus::OwnedObjectPath;
use zbus::names::UniqueName;

use crate::state::{
    self, Adapter, Address, AgentRequest, BluetoothState, Device, DeviceId, DeviceKind, RequestId,
    RequestKind, Rfkill,
};

/// The BlueZ interfaces the service reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Interface {
    Adapter,
    Device,
    Battery,
}

impl Interface {
    pub(crate) const ALL: [Self; 3] = [Self::Adapter, Self::Device, Self::Battery];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Adapter => "org.bluez.Adapter1",
            Self::Device => "org.bluez.Device1",
            Self::Battery => "org.bluez.Battery1",
        }
    }

    /// The properties a change of which changes what the service shows. Devices change
    /// `ManufacturerData` and `ServiceData` with nearly every advertisement while discovering;
    /// the mirror drops those.
    pub(crate) fn shown(self) -> &'static [&'static str] {
        match self {
            Self::Adapter => &[
                "Address",
                "Name",
                "Alias",
                "Powered",
                "Discovering",
                "Discoverable",
            ],
            Self::Device => &[
                "Address",
                "Adapter",
                "Alias",
                "Name",
                "Icon",
                "Paired",
                "Bonded",
                "Trusted",
                "Connected",
                "Blocked",
                "RSSI",
            ],
            Self::Battery => &["Percentage"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdapterProperties {
    pub(crate) address: Address,
    pub(crate) name: String,
    pub(crate) alias: String,
    pub(crate) powered: bool,
    pub(crate) discovering: bool,
    pub(crate) discoverable: bool,
}

impl AdapterProperties {
    /// `None` without a valid `Address`, which identifies the adapter.
    pub(crate) fn parse(props: &Props) -> Option<Self> {
        let address = props.get::<String>("Address")?.parse().ok()?;
        let name = shown(props.get::<String>("Name")).unwrap_or_default();
        Some(Self {
            address,
            alias: shown(props.get::<String>("Alias")).unwrap_or_else(|| name.clone()),
            name,
            powered: flag(props, "Powered"),
            discovering: flag(props, "Discovering"),
            discoverable: flag(props, "Discoverable"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "BlueZ's own flags, one field each"
)]
pub(crate) struct DeviceProperties {
    pub(crate) address: Address,
    pub(crate) adapter: OwnedObjectPath,
    pub(crate) alias: String,
    pub(crate) name: Option<String>,
    pub(crate) kind: DeviceKind,
    pub(crate) paired: bool,
    pub(crate) bonded: bool,
    pub(crate) trusted: bool,
    pub(crate) connected: bool,
    pub(crate) blocked: bool,
    pub(crate) rssi: Option<i16>,
}

/// A name or alias as the state shows it: devices in the air choose them, so one bounded line.
fn shown(name: Option<String>) -> Option<String> {
    name.map(|name| bounded_line(name, MAX_NAME_CHARS))
}

impl DeviceProperties {
    /// `None` without a valid `Address` and `Adapter`, which identify the device.
    pub(crate) fn parse(props: &Props) -> Option<Self> {
        let address: Address = props.get::<String>("Address")?.parse().ok()?;
        let adapter = props.get::<OwnedObjectPath>("Adapter")?;
        let name = shown(props.get::<String>("Name"));
        // BlueZ always sends an alias; its own fallback is the address with dashes
        let alias = shown(props.get::<String>("Alias"))
            .or_else(|| name.clone())
            .unwrap_or_else(|| address.to_string().replace(':', "-"));
        Some(Self {
            address,
            adapter,
            alias,
            name,
            kind: props
                .get::<String>("Icon")
                .map_or(DeviceKind::Other, |icon| DeviceKind::from_icon(&icon)),
            paired: flag(props, "Paired"),
            bonded: flag(props, "Bonded"),
            trusted: flag(props, "Trusted"),
            connected: flag(props, "Connected"),
            blocked: flag(props, "Blocked"),
            rssi: props.get::<i16>("RSSI"),
        })
    }
}

/// A battery's charge in percent; `None` without a valid `Percentage`.
fn parse_battery(props: &Props) -> Option<u8> {
    Some(props.get::<u8>("Percentage")?.min(100))
}

/// A missing flag, or one of another type, is false.
fn flag(props: &Props, name: &str) -> bool {
    props.get::<bool>(name).unwrap_or_default()
}

#[cfg(test)]
thread_local! {
    /// How many times a test's thread parsed the mirror.
    pub(crate) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the service knows of BlueZ's objects, by object path, as of a read of the mirror.
#[derive(Debug, Default)]
pub(crate) struct Objects {
    pub(crate) adapters: HashMap<OwnedObjectPath, AdapterProperties>,
    pub(crate) devices: HashMap<OwnedObjectPath, DeviceProperties>,
    pub(crate) batteries: HashMap<OwnedObjectPath, u8>,
}

impl Objects {
    /// The objects of `owner` the mirror has read. One without what identifies it is left out.
    pub(crate) fn read(mirror: &Mirror, owner: &UniqueName<'_>) -> Self {
        #[cfg(test)]
        READS.with(|reads| reads.set(reads.get() + 1));
        let of = |interface: Interface| {
            mirror
                .objects(owner, interface.name())
                .map(|(path, props)| (OwnedObjectPath::from(path.clone()), props))
        };
        Self {
            adapters: of(Interface::Adapter)
                .filter_map(|(path, props)| Some((path, AdapterProperties::parse(props)?)))
                .collect(),
            devices: of(Interface::Device)
                .filter_map(|(path, props)| Some((path, DeviceProperties::parse(props)?)))
                .collect(),
            batteries: of(Interface::Battery)
                .filter_map(|(path, props)| Some((path, parse_battery(props)?)))
                .collect(),
        }
    }

    /// Whether an adapter or device is at `path`.
    pub(crate) fn contains(&self, path: &OwnedObjectPath) -> bool {
        self.adapters.contains_key(path) || self.devices.contains_key(path)
    }

    /// The adapters, the default one first: by their index, `hci0` before `hci1` before `hci10`.
    pub(crate) fn adapters_in_order(&self) -> Vec<(&OwnedObjectPath, &AdapterProperties)> {
        let mut adapters: Vec<_> = self.adapters.iter().collect();
        adapters.sort_by_key(|(path, _)| (index(path), path.as_str()));
        adapters
    }

    pub(crate) fn adapter_path(&self, address: Address) -> Option<&OwnedObjectPath> {
        self.adapters
            .iter()
            .find(|(_, adapter)| adapter.address == address)
            .map(|(path, _)| path)
    }

    /// The adapter with `address`, with its path.
    pub(crate) fn adapter_entry(
        &self,
        address: Address,
    ) -> Option<(&OwnedObjectPath, &AdapterProperties)> {
        self.adapters
            .iter()
            .find(|(_, adapter)| adapter.address == address)
    }

    /// The device `id` names, with its path.
    pub(crate) fn device_entry(
        &self,
        id: DeviceId,
    ) -> Option<(&OwnedObjectPath, &DeviceProperties)> {
        let adapter = self.adapter_path(id.adapter)?;
        self.devices
            .iter()
            .find(|(_, device)| device.address == id.device && device.adapter == *adapter)
    }

    /// The device at `path`, with its id; `None` when there's none, or its adapter isn't known.
    pub(crate) fn device(&self, path: &OwnedObjectPath) -> Option<(DeviceId, &DeviceProperties)> {
        let device = self.devices.get(path)?;
        let adapter = self.adapters.get(&device.adapter)?;
        let id = DeviceId {
            adapter: adapter.address,
            device: device.address,
        };
        Some((id, device))
    }

    /// The published state: BlueZ's objects with what the run adds to them: the radio's block and
    /// the agent's question. `busy` says which objects an operation runs on, which the cap on
    /// unpaired devices spares.
    pub(crate) fn state(
        &self,
        busy: impl Fn(&OwnedObjectPath) -> bool,
        rfkill: Option<Rfkill>,
        request: Option<(RequestId, &OwnedObjectPath, &RequestKind)>,
    ) -> BluetoothState {
        let adapters = self
            .adapters_in_order()
            .into_iter()
            .map(|(_, adapter)| Adapter {
                address: adapter.address,
                name: adapter.name.clone(),
                alias: adapter.alias.clone(),
                powered: adapter.powered,
                discovering: adapter.discovering,
                discoverable: adapter.discoverable,
            })
            .collect();
        let mut busy_devices = HashSet::new();
        let mut devices: Vec<Device> = self
            .devices
            .keys()
            .filter_map(|path| {
                let (id, device) = self.device(path)?;
                if busy(path) {
                    busy_devices.insert(id);
                }
                Some(Device {
                    id,
                    alias: device.alias.clone(),
                    name: device.name.clone(),
                    kind: device.kind,
                    paired: device.paired,
                    bonded: device.bonded,
                    trusted: device.trusted,
                    connected: device.connected,
                    blocked: device.blocked,
                    battery: self.batteries.get(path).copied(),
                    rssi: device.rssi,
                })
            })
            .collect();
        state::cap_unpaired(&mut devices, &busy_devices);
        state::sort_devices(&mut devices);
        BluetoothState {
            adapters,
            devices,
            discovering: self.adapters.values().any(|adapter| adapter.discovering),
            rfkill,
            request: request.and_then(|(id, path, kind)| {
                let (device, properties) = self.device(path)?;
                Some(AgentRequest {
                    id,
                    device,
                    alias: properties.alias.clone(),
                    kind: kind.clone(),
                })
            }),
        }
    }
}

/// The number at the end of an adapter's path, `/org/bluez/hci1`; `u32::MAX` for another path.
fn index(path: &OwnedObjectPath) -> u32 {
    path.as_str()
        .rsplit('/')
        .next()
        .and_then(|name| name.strip_prefix("hci"))
        .and_then(|number| number.parse().ok())
        .unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use zbus::{ObjectPath, Variant};

    use super::*;
    use crate::state::RequestKind;

    const OWNER: &str = ":1.5";
    const HCI0: &str = "/org/bluez/hci0";
    const HEADPHONES: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";

    fn path(text: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(text).unwrap()
    }

    fn owner() -> UniqueName<'static> {
        UniqueName::try_from(OWNER).unwrap()
    }

    type Entries = Vec<(&'static str, Variant<'static>)>;

    fn adapter(address: &str) -> Entries {
        vec![
            ("Address", Variant::from(address.to_owned())),
            ("Name", Variant::from("laptop")),
            ("Alias", Variant::from("My laptop")),
            ("Powered", Variant::from(true)),
            ("Discovering", Variant::from(false)),
            ("Discoverable", Variant::from(false)),
            ("Pairable", Variant::from(true)),
        ]
    }

    fn device(address: &str, adapter: &str) -> Entries {
        vec![
            ("Address", Variant::from(address.to_owned())),
            (
                "Adapter",
                Variant::from(ObjectPath::try_from(adapter.to_owned()).unwrap()),
            ),
            ("Alias", Variant::from("Headphones")),
            ("Name", Variant::from("WH-1000XM4")),
            ("Icon", Variant::from("audio-headphones")),
            ("Paired", Variant::from(true)),
            ("Bonded", Variant::from(true)),
            ("Trusted", Variant::from(true)),
            ("Connected", Variant::from(false)),
            ("Blocked", Variant::from(false)),
            ("RSSI", Variant::from(-60_i16)),
        ]
    }

    fn without(mut entries: Entries, gone: &[&str]) -> Entries {
        entries.retain(|(name, _)| !gone.contains(name));
        entries
    }

    fn props(entries: Entries) -> Props {
        Props::from_entries(entries)
    }

    fn put(mirror: &mut Mirror, at: &str, interface: Interface, entries: Entries) {
        mirror.fill(
            &owner(),
            &ObjectPath::try_from(at.to_owned()).unwrap(),
            interface.name(),
            entries,
        );
    }

    #[test]
    fn an_adapter_is_read_from_its_properties() {
        let adapter = AdapterProperties::parse(&props(adapter("00:1A:7D:DA:71:13"))).unwrap();
        assert_eq!(
            adapter,
            AdapterProperties {
                address: "00:1A:7D:DA:71:13".parse().unwrap(),
                name: "laptop".into(),
                alias: "My laptop".into(),
                powered: true,
                discovering: false,
                discoverable: false,
            }
        );
    }

    #[test]
    fn a_device_is_read_from_its_properties() {
        let device = DeviceProperties::parse(&props(device("AA:BB:CC:DD:EE:FF", HCI0))).unwrap();
        assert_eq!(
            device,
            DeviceProperties {
                address: "AA:BB:CC:DD:EE:FF".parse().unwrap(),
                adapter: path(HCI0),
                alias: "Headphones".into(),
                name: Some("WH-1000XM4".into()),
                kind: DeviceKind::Headphones,
                paired: true,
                bonded: true,
                trusted: true,
                connected: false,
                blocked: false,
                rssi: Some(-60),
            }
        );
    }

    #[test]
    fn a_device_without_name_alias_or_rssi_falls_back() {
        let entries = without(
            device("AA:BB:CC:DD:EE:FF", HCI0),
            &["Name", "Alias", "RSSI", "Icon"],
        );
        let device = DeviceProperties::parse(&props(entries)).unwrap();
        assert_eq!(device.name, None);
        assert_eq!(device.alias, "AA-BB-CC-DD-EE-FF");
        assert_eq!(device.rssi, None);
        assert_eq!(device.kind, DeviceKind::Other);
    }

    #[test]
    fn values_of_the_wrong_type_count_as_missing() {
        let mut entries = without(device("AA:BB:CC:DD:EE:FF", HCI0), &["Connected", "RSSI"]);
        entries.push(("Connected", Variant::from("yes")));
        entries.push(("RSSI", Variant::from(-60_i32)));
        let device = DeviceProperties::parse(&props(entries)).unwrap();
        assert!(!device.connected);
        assert_eq!(device.rssi, None);
    }

    #[test]
    fn objects_without_a_valid_address_or_adapter_are_left_out() {
        assert_eq!(
            AdapterProperties::parse(&props(adapter("not an address"))),
            None
        );
        let entries = without(device("AA:BB:CC:DD:EE:FF", HCI0), &["Adapter"]);
        assert_eq!(DeviceProperties::parse(&props(entries)), None);
        let entries = without(device("AA:BB:CC:DD:EE:FF", HCI0), &["Address"]);
        assert_eq!(DeviceProperties::parse(&props(entries)), None);
    }

    #[test]
    fn a_battery_above_100_percent_is_100() {
        let battery = |percentage: u8| props(vec![("Percentage", Variant::from(percentage))]);
        assert_eq!(parse_battery(&battery(42)), Some(42));
        assert_eq!(parse_battery(&battery(250)), Some(100));
        assert_eq!(parse_battery(&props(Vec::new())), None);
    }

    fn laptop() -> Mirror {
        let mut mirror = Mirror::detached();
        put(
            &mut mirror,
            HCI0,
            Interface::Adapter,
            adapter("00:1A:7D:DA:71:13"),
        );
        put(
            &mut mirror,
            HEADPHONES,
            Interface::Device,
            device("AA:BB:CC:DD:EE:FF", HCI0),
        );
        put(
            &mut mirror,
            HEADPHONES,
            Interface::Battery,
            vec![("Percentage", Variant::from(80_u8))],
        );
        mirror
    }

    #[test]
    fn the_mirror_fills_adapters_devices_and_batteries() {
        let mut mirror = laptop();
        // an object without what identifies it is left out
        put(
            &mut mirror,
            "/org/bluez/hci1",
            Interface::Adapter,
            adapter("nonsense"),
        );
        let objects = Objects::read(&mirror, &owner());
        assert_eq!(objects.adapters.len(), 1);
        assert_eq!(objects.batteries.get(&path(HEADPHONES)), Some(&80));
        let id = DeviceId {
            adapter: "00:1A:7D:DA:71:13".parse().unwrap(),
            device: "AA:BB:CC:DD:EE:FF".parse().unwrap(),
        };
        assert_eq!(
            objects.device_entry(id).map(|(path, _)| path),
            Some(&path(HEADPHONES))
        );
        assert_eq!(objects.device(&path(HEADPHONES)).unwrap().0, id);
        assert!(objects.contains(&path(HCI0)));
        assert!(!objects.contains(&path("/org/bluez/hci1")));
    }

    #[test]
    fn adapters_are_in_the_order_of_their_index() {
        let mut mirror = Mirror::detached();
        for (index, object) in ["/org/bluez/hci10", "/org/bluez/hci2", "/org/bluez/hci0"]
            .into_iter()
            .enumerate()
        {
            put(
                &mut mirror,
                object,
                Interface::Adapter,
                adapter(&format!("00:00:00:00:00:0{index}")),
            );
        }
        let objects = Objects::read(&mirror, &owner());
        let order: Vec<&str> = objects
            .adapters_in_order()
            .into_iter()
            .map(|(path, _)| path.as_str())
            .collect();
        assert_eq!(
            order,
            ["/org/bluez/hci0", "/org/bluez/hci2", "/org/bluez/hci10"]
        );
    }

    #[test]
    fn the_state_adds_the_radio_and_question() {
        let objects = Objects::read(&laptop(), &owner());
        let kind = RequestKind::Confirm { passkey: 7 };
        let rfkill = Some(Rfkill {
            soft_blocked: true,
            ..Rfkill::default()
        });
        let state = objects.state(
            |_| false,
            rfkill,
            Some((RequestId(3), &path(HEADPHONES), &kind)),
        );
        let headphones = &state.devices[0];
        assert_eq!(headphones.battery, Some(80));
        assert_eq!(state.rfkill, rfkill);
        let request = state.request.unwrap();
        assert_eq!(
            (request.id, request.alias.as_str()),
            (RequestId(3), "Headphones")
        );
        assert_eq!(request.kind, kind);
        assert!(!state.discovering);
    }

    #[test]
    fn a_question_about_a_device_that_isnt_there_isnt_shown() {
        let objects = Objects::read(&laptop(), &owner());
        let kind = RequestKind::Authorize;
        let unknown = path("/org/bluez/hci0/dev_AA_00_00_00_00_09");
        let state = objects.state(|_| false, None, Some((RequestId(1), &unknown, &kind)));
        assert_eq!(state.request, None);
    }

    #[test]
    fn names_and_aliases_are_bounded_clean_lines() {
        let mut entries = without(device("AA:BB:CC:DD:EE:FF", HCI0), &["Name", "Alias"]);
        entries.push(("Name", Variant::from("Head\u{202e}\nphones")));
        entries.push(("Alias", Variant::from("a".repeat(100_000))));
        let device = DeviceProperties::parse(&props(entries)).unwrap();
        assert_eq!(device.name.as_deref(), Some("Head phones"));
        assert_eq!(device.alias.chars().count(), MAX_NAME_CHARS);
    }
}
