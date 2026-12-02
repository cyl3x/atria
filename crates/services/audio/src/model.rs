//! What the PipeWire thread knows, as plain data, and what follows from it: which objects to bind,
//! when the state is complete, where a write goes, and the snapshot. Calling into PipeWire is the
//! thread module's, so this one is testable without PipeWire.
//!
//! The rules for volumes are in `volume.rs`.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::mem;
use std::time::SystemTime;

use serde::Deserialize;
use tracing::{debug, warn};

use crate::Error;
use crate::kind::{bus_of, kind_of};
use crate::pod::{self, Change};
use crate::state::{
    AudioState, Card, CardProfile, Device, DeviceBus, DeviceId, DeviceKind, Direction, NodeId,
    Port, Stream, Use, UseKind,
};
use crate::volume::{self, Channels};

/// PipeWire's core object: sync replies and fatal errors come from it, and the defaults are
/// metadata about it.
pub(crate) const CORE: u32 = 0;
/// The service's own client object, which PipeWire creates with the connection.
const CLIENT: u32 = 1;
const DEFAULT_SINK: &str = "default.audio.sink";
const DEFAULT_SOURCE: &str = "default.audio.source";
/// What the user chose; WirePlumber follows it with the default when the device is there.
const CONFIGURED_SINK: &str = "default.configured.audio.sink";
const CONFIGURED_SOURCE: &str = "default.configured.audio.source";
pub(crate) const JSON: &str = "Spa:String:JSON";
/// What a sink's monitor is called after its sink, as `pactl` names it.
const MONITOR_SUFFIX: &str = ".monitor";
/// The param-info flag that says a param can be read; a param that can't be isn't enumerated.
const READABLE: u32 = pipewire::spa::sys::SPA_PARAM_INFO_READ;

/// A change a config asked for, absolute: it names its target and value rather than a step from
/// the current state, which may have changed by the time it runs.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::enum_variant_names,
    reason = "each variant is named for the action it carries"
)]
pub(crate) enum Command {
    SetVolume { node: DeviceId, volume: f32 },
    SetMuted { node: DeviceId, muted: bool },
    SetDefault { direction: Direction, name: String },
    SetProfile { card: String, profile: String },
    SetPort { node: NodeId, port: String },
}

/// A request from the services runtime to the PipeWire thread.
#[derive(Debug)]
pub(crate) enum Request {
    Command(Command),
    /// Whether a window reads the devices: every sink and source is bound while it does, so each
    /// is known.
    Devices(bool),
    /// Whether a window reads the streams: every playing stream and every recording one is bound
    /// while it does.
    Streams(bool),
    /// Whether a window reads the cards: every sound card's profiles are read while it does.
    Profiles(bool),
    Stop,
}

/// A registry global the service follows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Global {
    Node {
        id: u32,
        node: NodeGlobal,
    },
    Device {
        id: u32,
    },
    /// A device of media class `Audio/Device`, a sound card.
    Card {
        id: u32,
        card: CardGlobal,
    },
    Metadata {
        id: u32,
        name: Option<String>,
    },
    /// A link from a port of the node `output` to one of the node `input`.
    Link {
        id: u32,
        output: u32,
        input: u32,
    },
    /// A client of PipeWire, as far as its global says: the process behind a connection.
    Client {
        id: u32,
        pid: Option<u32>,
    },
}

/// What a sound card's global properties say, before it's bound.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CardGlobal {
    name: String,
    description: Option<String>,
    /// `device.api` is `bluez5`. The registry's global carries no `api.bluez5.address`; the bound
    /// device's info does.
    bluetooth: bool,
}

impl CardGlobal {
    /// The card a device's properties describe; `None` for a device that isn't an `Audio/Device`
    /// or has no `device.name`.
    pub(crate) fn read<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        if get("media.class") != Some("Audio/Device") {
            return None;
        }
        Some(Self {
            name: get("device.name")?.to_owned(),
            description: get("device.description").map(str::to_owned),
            bluetooth: get("device.api") == Some("bluez5"),
        })
    }
}

/// The Bluetooth address a bound device's properties carry, in upper case.
pub(crate) fn bluetooth_address<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Option<String> {
    get("api.bluez5.address").map(str::to_uppercase)
}

/// A link between two nodes, as seen in the registry.
#[derive(Debug, Clone, Copy)]
struct Link {
    output: u32,
    input: u32,
    at: SystemTime,
}

/// What a node's global properties say, before it's bound.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct NodeGlobal {
    name: Option<String>,
    description: Option<String>,
    device: Option<u32>,
    class: Class,
    /// `application.name`, which streams carry.
    app: Option<String>,
    /// `client.id`: the connection that made the node.
    client: Option<u32>,
    /// `object.serial`, which only grows while PipeWire runs; global ids are reused.
    serial: Option<u64>,
}

impl NodeGlobal {
    pub(crate) fn read<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Self {
        Self {
            name: get("node.name").map(str::to_owned),
            description: get("node.description")
                .or_else(|| get("node.nick"))
                .map(str::to_owned),
            device: get("device.id").and_then(|id| id.parse().ok()),
            class: Class::read(get("media.class")),
            app: get("application.name").map(str::to_owned),
            client: get("client.id").and_then(|id| id.parse().ok()),
            serial: get("object.serial").and_then(|serial| serial.parse().ok()),
        }
    }

    /// The device's description, else its name: what a source is called without its application.
    fn label_of_device(&self) -> Option<String> {
        self.description.clone().or_else(|| self.name.clone())
    }

    /// What to call it: the application, else the description, else the node name.
    fn label(&self) -> Option<String> {
        self.app
            .clone()
            .or_else(|| self.description.clone())
            .or_else(|| self.name.clone())
    }
}

/// What a node is, by its `media.class`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Class {
    /// `Audio/Sink`, and its subclasses: named as the default source, it's recorded from its
    /// monitor.
    Sink,
    /// `Audio/Source`, and its subclasses, such as a microphone.
    Source,
    /// `Stream/Output/Audio`: an application playing.
    Playback,
    /// `Stream/Input/Audio`, and its qualified classes: an application recording.
    Capture,
    /// `Video/Source`: a camera, or a screen shared.
    Video,
    /// `Stream/Input/Video`, and its qualified classes: an application receiving a camera or a
    /// screen.
    VideoCapture,
    #[default]
    Other,
}

impl Class {
    fn read(class: Option<&str>) -> Self {
        let Some(class) = class else {
            return Self::Other;
        };
        let within = |kind: &str| {
            class
                .strip_prefix(kind)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        if within("Audio/Sink") {
            Self::Sink
        } else if within("Audio/Source") {
            Self::Source
        } else if class == "Stream/Output/Audio" {
            Self::Playback
        } else if within("Stream/Input/Audio") {
            Self::Capture
        } else if within("Video/Source") {
            Self::Video
        } else if within("Stream/Input/Video") {
            Self::VideoCapture
        } else {
            Self::Other
        }
    }
}

/// What a bound node's info says about where its volume lives.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct NodeInfo {
    description: Option<String>,
    device: Option<u32>,
    route_device: Option<i32>,
    pro_audio: bool,
    /// `device.profile.description`.
    profile: Option<String>,
    /// `media.name`, which a stream changes as it plays.
    media: Option<String>,
    app: Option<String>,
    /// `device.form-factor`.
    form_factor: Option<String>,
    bus: DeviceBus,
    /// `device.icon-name`.
    icon_name: Option<String>,
    bluetooth_address: Option<String>,
}

impl NodeInfo {
    pub(crate) fn read<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Self {
        Self {
            description: get("node.description")
                .or_else(|| get("node.nick"))
                .map(str::to_owned),
            device: get("device.id").and_then(|id| id.parse().ok()),
            route_device: get("card.profile.device").and_then(|device| device.parse().ok()),
            pro_audio: matches!(get("device.profile.pro"), Some("true" | "1")),
            profile: get("device.profile.description").map(str::to_owned),
            media: get("media.name").map(str::to_owned),
            app: get("application.name").map(str::to_owned),
            form_factor: get("device.form-factor").map(str::to_owned),
            bus: bus_of(get("device.bus")),
            icon_name: get("device.icon-name").map(str::to_owned),
            bluetooth_address: bluetooth_address(&get),
        }
    }

    /// What the device is, for a node of `direction`.
    fn kind(&self, direction: Direction) -> DeviceKind {
        kind_of(
            direction,
            self.form_factor.as_deref(),
            self.icon_name.as_deref(),
        )
    }
}

/// Reads a default device's name from the `default` metadata: JSON `{"name": …}`, typed as such.
/// `None` when removed, typed otherwise, or not of that shape.
pub(crate) fn default_name(kind: Option<&str>, value: Option<&str>) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    let value = value?;
    if kind != Some(JSON) {
        warn!(
            kind,
            value, "a default device that isn't typed as JSON, ignored"
        );
        return None;
    }
    match serde_json::from_str::<Named>(value) {
        Ok(named) => Some(named.name),
        Err(error) => {
            warn!(%error, value, "a default device that isn't {{\"name\": …}}, ignored");
            None
        }
    }
}

/// Whether a bound object's first events have arrived: a sync sent after the bind has returned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Loading {
    #[default]
    Unsynced,
    Syncing(i32),
    Loaded,
}

impl Loading {
    fn synced(&mut self, seq: i32) {
        if *self == Self::Unsynced {
            *self = Self::Syncing(seq);
        }
    }

    fn done(&mut self, seq: i32) {
        if matches!(*self, Self::Syncing(sent) if sent <= seq) {
            *self = Self::Loaded;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BoundNode {
    loading: Loading,
    info: Option<NodeInfo>,
    channels: Option<Channels>,
    mute: Option<bool>,
    /// A volume that waits for the node's device to be read, after a write or a change.
    queued_volume: Option<f32>,
    /// A mute that waits for the node's device to be read.
    queued_mute: Option<bool>,
    /// What a sink's monitor ports record at: always on the node's `Props`, never on a route.
    monitor: Option<Channels>,
    monitor_mute: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct BoundDevice {
    loading: Loading,
    /// The active routes by the card profile device they route.
    routes: BTreeMap<i32, Route>,
    /// Every route the device enumerates, the active ones and the ones nothing routes through.
    choices: Vec<pod::RouteChoice>,
    /// The flags of the `Route` and `EnumRoute` params in the device's latest info. The serial
    /// flag of either flips whenever its routes change.
    route_flags: Option<ParamFlags>,
    /// The routes changed since they were last read.
    stale: bool,
    /// The profiles the device enumerates, in its order; read only while profiles are wanted.
    profiles: Vec<pod::ProfileChoice>,
    /// The index of the device's active profile.
    profile: Option<i32>,
    /// The flags of the `Profile` and `EnumProfile` params in the device's latest info, kept only
    /// while profiles are wanted.
    profile_flags: Option<ParamFlags>,
    /// The profiles changed since they were last read.
    profiles_stale: bool,
    /// `api.bluez5.address` of the device's properties, in upper case.
    address: Option<String>,
}

/// What a device's info lists for a param and for its enumeration: the flags of each, as PipeWire
/// sends them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ParamFlags {
    /// The param's own: its serial flips with a change of the value, and it says whether it can
    /// be read.
    pub(crate) param: u32,
    /// The enumeration's: its serial flips when the choices change, which includes the
    /// availability of a port nothing is routed through. 0 when the device lists none.
    pub(crate) enumerated: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct Route {
    index: i32,
    channels: Option<Channels>,
    mute: Option<bool>,
    step: Option<f32>,
    unavailable: bool,
}

/// Global ids of objects to bind or drop.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Objects {
    pub(crate) metadata: Option<u32>,
    pub(crate) nodes: Vec<u32>,
    pub(crate) devices: Vec<u32>,
}

/// What the thread changes in its bound objects, in this order: drop the ones whose globals are
/// gone (their ids may be back as new objects), bind the new ones, drop the ones that aren't
/// wanted.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Bindings {
    pub(crate) dead: Objects,
    pub(crate) bind: Objects,
    pub(crate) unbind: Objects,
}

/// Makes `bound` hold exactly the `wanted` ids: new ones start as their default and are listed in
/// `bind`, the others are dropped and listed in `unbind`.
fn rebind<T: Default>(
    bound: &mut BTreeMap<u32, T>,
    wanted: &BTreeSet<u32>,
    bind: &mut Vec<u32>,
    unbind: &mut Vec<u32>,
) {
    for &id in wanted {
        if let Entry::Vacant(entry) = bound.entry(id) {
            bind.push(id);
            entry.insert(T::default());
        }
    }
    bound.retain(|id, _| {
        let kept = wanted.contains(id);
        if !kept {
            unbind.push(*id);
        }
        kept
    });
}

#[derive(Debug, PartialEq, Eq)]
struct Wanted {
    metadata: Option<u32>,
    nodes: BTreeSet<u32>,
    devices: BTreeSet<u32>,
}

/// Where a node's volume and mute are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// The node's own `Props`.
    Node,
    /// The `Route` of the node's device for the card profile device `route_device`.
    Route { device: u32, route_device: i32 },
    /// The node's device decides, but its routes are being read: at first, after they changed,
    /// and after a write.
    Unknown,
}

/// Where the volume of a node with `info` lives: on its device's route when the node belongs to a
/// device and a card profile device, isn't a pro-audio node, and the device has a route with a
/// volume for it; otherwise on the node's `Props`. `device` is the bound device the info names.
fn target(info: &NodeInfo, device: Option<&BoundDevice>) -> Target {
    let (Some(device_id), Some(route_device), false) =
        (info.device, info.route_device, info.pro_audio)
    else {
        return Target::Node;
    };
    let Some(device) = device else {
        return Target::Node;
    };
    if device.loading != Loading::Loaded {
        return Target::Unknown;
    }
    match device.routes.get(&route_device) {
        Some(route) if route.channels.is_some() => Target::Route {
            device: device_id,
            route_device,
        },
        _ => Target::Node,
    }
}

/// A write to send to PipeWire.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Write {
    Node {
        node: u32,
        change: Change,
    },
    Route {
        device: u32,
        index: i32,
        route_device: i32,
        change: Change,
    },
    /// The route `index` of the card profile device `route_device`, as it is.
    Port {
        device: u32,
        index: i32,
        route_device: i32,
    },
    /// The profile at `index` of the device's profiles.
    Profile {
        device: u32,
        index: i32,
    },
    /// A JSON value for `key` on the `default` metadata, about the core.
    Metadata {
        metadata: u32,
        key: &'static str,
        value: String,
    },
}

/// What the thread carries out after a turn of its loop, outside any callback.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Plan {
    pub(crate) bindings: Bindings,
    /// The devices whose routes are read again.
    pub(crate) enumerations: Vec<u32>,
    /// The devices whose profiles are read again.
    pub(crate) profile_enumerations: Vec<u32>,
    pub(crate) writes: Vec<Write>,
    pub(crate) sync: bool,
}

#[derive(Debug, Default, PartialEq)]
struct Defaults {
    sink: Option<String>,
    source: Option<String>,
}

/// Everything the PipeWire thread knows. Listeners record into it; the thread acts on it between
/// turns of its loop.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags: devices, streams, profiles, ready, and stop"
)]
pub(crate) struct Model {
    nodes: BTreeMap<u32, NodeGlobal>,
    device_globals: BTreeSet<u32>,
    /// The sound cards among the devices.
    cards: BTreeMap<u32, CardGlobal>,
    /// Whether every card's profiles are read and followed.
    profiles: bool,
    links: BTreeMap<u32, Link>,
    /// The process of each client that says it.
    clients: BTreeMap<u32, u32>,
    /// Whether every sink and source is bound, for a picker of devices.
    devices: bool,
    /// Whether every playing and every recording stream is bound, for a mixer.
    streams: bool,
    /// The global id of the metadata named `default`.
    metadata: Option<u32>,
    defaults: Defaults,
    bound_metadata: Option<(u32, Loading)>,
    bound_nodes: BTreeMap<u32, BoundNode>,
    bound_devices: BTreeMap<u32, BoundDevice>,
    dead: Objects,
    round_trips: u32,
    sync: Option<i32>,
    ready: bool,
    commands: VecDeque<Command>,
    fatal: Option<Error>,
    stop: bool,
}

impl Model {
    pub(crate) fn global_added(&mut self, global: Global) {
        self.global_added_at(global, SystemTime::now());
    }

    /// [`global_added`](Self::global_added) for a global seen at `at`.
    pub(crate) fn global_added_at(&mut self, global: Global, at: SystemTime) {
        match global {
            Global::Node { id, node } => {
                self.nodes.insert(id, node);
            }
            Global::Device { id } => {
                self.device_globals.insert(id);
            }
            Global::Card { id, card } => {
                self.device_globals.insert(id);
                self.cards.insert(id, card);
            }
            Global::Metadata { id, name } => {
                if name.as_deref() == Some("default") && self.metadata.is_none() {
                    debug!(id, "the default metadata");
                    self.metadata = Some(id);
                }
            }
            Global::Link { id, output, input } => {
                self.links.insert(id, Link { output, input, at });
            }
            Global::Client { id, pid } => {
                if let Some(pid) = pid {
                    self.clients.insert(id, pid);
                }
            }
        }
    }

    pub(crate) fn global_removed(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.device_globals.remove(&id);
        self.cards.remove(&id);
        self.links.remove(&id);
        self.clients.remove(&id);
        if self.metadata == Some(id) {
            self.metadata = None;
            self.defaults = Defaults::default();
        }
        if self.bound_nodes.remove(&id).is_some() {
            debug!(id, "a bound node is gone");
            self.dead.nodes.push(id);
        }
        if self.bound_devices.remove(&id).is_some() {
            debug!(id, "a bound device is gone");
            self.dead.devices.push(id);
        }
        if self.bound_metadata.is_some_and(|(bound, _)| bound == id) {
            self.bound_metadata = None;
            self.dead.metadata = Some(id);
        }
    }

    pub(crate) fn metadata_property(
        &mut self,
        subject: u32,
        key: Option<&str>,
        kind: Option<&str>,
        value: Option<&str>,
    ) {
        if subject != CORE {
            return;
        }
        match key {
            None => self.defaults = Defaults::default(),
            Some(DEFAULT_SINK) => {
                self.defaults.sink = default_name(kind, value);
                debug!(sink = ?self.defaults.sink, "default sink");
            }
            Some(DEFAULT_SOURCE) => {
                self.defaults.source = default_name(kind, value);
                debug!(source = ?self.defaults.source, "default source");
            }
            Some(_) => {}
        }
    }

    pub(crate) fn node_info(&mut self, id: u32, info: NodeInfo) {
        if let Some(node) = self.bound_nodes.get_mut(&id) {
            debug!(id, ?info, "node info");
            node.info = Some(info);
        }
    }

    pub(crate) fn node_props(&mut self, id: u32, props: &pod::Props) {
        let Some(node) = self.bound_nodes.get_mut(&id) else {
            return;
        };
        if let Some(volumes) = props.volumes.as_ref().filter(|volumes| !volumes.is_empty()) {
            if let Some(channels) = Channels::read(volumes, props.positions.as_deref()) {
                debug!(
                    id,
                    volumes = ?channels.volumes(),
                    mute = props.mute,
                    "node volumes"
                );
                node.channels = Some(channels);
            } else {
                warn!(
                    id,
                    ?props,
                    "node volumes without a matching channel map, ignored"
                );
            }
        }
        if let Some(mute) = props.mute {
            node.mute = Some(mute);
        }
        if let Some(volumes) = props
            .monitor_volumes
            .as_ref()
            .filter(|volumes| !volumes.is_empty())
        {
            if let Some(channels) = Channels::read(volumes, props.positions.as_deref()) {
                node.monitor = Some(channels);
            } else {
                warn!(
                    id,
                    ?props,
                    "monitor volumes without a matching channel map, ignored"
                );
            }
        }
        if let Some(mute) = props.monitor_mute {
            node.monitor_mute = Some(mute);
        }
    }

    /// Records one of a device's routes; `index` is its place in the device's list, which PipeWire
    /// sends whole on every change.
    pub(crate) fn device_route(&mut self, id: u32, index: u32, route: pod::Route) {
        let Some(device) = self.bound_devices.get_mut(&id) else {
            return;
        };
        if index == 0 {
            device.routes.clear();
        }
        let props = route.props.unwrap_or_default();
        let channels = props
            .volumes
            .as_deref()
            .and_then(|volumes| Channels::read(volumes, props.positions.as_deref()));
        debug!(
            id,
            route = route.index,
            route_device = route.device,
            volumes = ?channels.as_ref().map(Channels::volumes),
            mute = props.mute,
            "device route"
        );
        device.routes.insert(
            route.device,
            Route {
                index: route.index,
                channels,
                mute: props.mute,
                step: props.step,
                unavailable: route.unavailable,
            },
        );
    }

    /// Records one of a device's enumerated routes; `index` is its place in the list.
    pub(crate) fn device_route_choice(&mut self, id: u32, index: u32, choice: pod::RouteChoice) {
        let Some(device) = self.bound_devices.get_mut(&id) else {
            return;
        };
        if index == 0 {
            device.choices.clear();
        }
        device.choices.push(choice);
    }

    /// Records the flags of the `Route` param a device's info lists; when they changed, its routes
    /// are read again.
    ///
    /// Subscribing to them isn't enough: for a device a client exports, as WirePlumber exports
    /// every ALSA and Bluetooth card, PipeWire asks the client for the changed params without
    /// waiting for the answer, so subscribers get the routes once and never again.
    pub(crate) fn device_info(&mut self, id: u32, route_flags: Option<ParamFlags>) {
        let (Some(device), Some(flags)) = (self.bound_devices.get_mut(&id), route_flags) else {
            return;
        };
        if device.route_flags == Some(flags) {
            return;
        }
        debug!(id, ?flags, "device routes changed");
        device.route_flags = Some(flags);
        device.stale = flags.param & READABLE != 0;
    }

    /// Records the Bluetooth address of a bound device's properties.
    pub(crate) fn device_props(&mut self, id: u32, address: Option<String>) {
        if let Some(device) = self.bound_devices.get_mut(&id) {
            device.address = address;
        }
    }

    /// Records the flags of the `Profile` and `EnumProfile` params a device's info lists; when they
    /// changed, its profiles are read again, for the reason [`device_info`](Self::device_info)
    /// gives. Ignored while profiles aren't wanted.
    pub(crate) fn device_profile_info(&mut self, id: u32, profile_flags: Option<ParamFlags>) {
        let (true, Some(device), Some(flags)) = (
            self.profiles,
            self.bound_devices.get_mut(&id),
            profile_flags,
        ) else {
            return;
        };
        if device.profile_flags == Some(flags) {
            return;
        }
        debug!(id, ?flags, "device profiles changed");
        device.profile_flags = Some(flags);
        device.profiles_stale = flags.param & READABLE != 0;
    }

    /// Records a device's active profile, by its index. Ignored while profiles aren't wanted.
    pub(crate) fn device_profile(&mut self, id: u32, index: i32) {
        if let (true, Some(device)) = (self.profiles, self.bound_devices.get_mut(&id)) {
            device.profile = Some(index);
        }
    }

    /// Records one of a device's enumerated profiles; `index` is its place in the list. Ignored
    /// while profiles aren't wanted.
    pub(crate) fn device_profile_choice(
        &mut self,
        id: u32,
        index: u32,
        choice: pod::ProfileChoice,
    ) {
        let (true, Some(device)) = (self.profiles, self.bound_devices.get_mut(&id)) else {
            return;
        };
        if index == 0 {
            device.profiles.clear();
        }
        device.profiles.push(choice);
    }

    /// The devices whose profiles are to be read again, loading until a sync sent after the
    /// request returns. None while profiles aren't wanted.
    fn plan_profile_enumerations(&mut self) -> Vec<u32> {
        if !self.profiles {
            return Vec::new();
        }
        self.bound_devices
            .iter_mut()
            .filter(|(_, device)| device.profiles_stale)
            .map(|(&id, device)| {
                device.profiles_stale = false;
                device.loading = Loading::Unsynced;
                device.profiles.clear();
                device.profile = None;
                id
            })
            .collect()
    }

    /// The devices whose routes are to be read again. Each is loading until a sync sent after the
    /// request returns: PipeWire answers the request first.
    fn plan_enumerations(&mut self) -> Vec<u32> {
        self.bound_devices
            .iter_mut()
            .filter(|(_, device)| device.stale)
            .map(|(&id, device)| {
                device.stale = false;
                device.loading = Loading::Unsynced;
                // a profile without an active route answers with none, which clears nothing
                device.routes.clear();
                device.choices.clear();
                id
            })
            .collect()
    }

    pub(crate) fn sync_done(&mut self, seq: i32) {
        self.round_trips = self.round_trips.saturating_add(1);
        if self.sync == Some(seq) {
            self.sync = None;
        }
        self.loadings().for_each(|loading| loading.done(seq));
    }

    /// Records an error PipeWire reported for `object`. Only an error on the connection (the core
    /// or the client) is fatal. One on any other object, such as a node whose transport failed, is
    /// logged and the run goes on, and so is `ENOENT` on any object: PipeWire sends it for objects
    /// that are gone, such as a removed node a write was on its way to.
    pub(crate) fn core_error(&mut self, object: u32, code: i32, message: &str) {
        let source = io::Error::from_raw_os_error(code.saturating_neg());
        let error = match source.kind() {
            io::ErrorKind::NotFound => {
                debug!(object, message, "PipeWire: no such object, ignored");
                return;
            }
            _ if object != CORE && object != CLIENT => {
                warn!(object, message, %source, "PipeWire: error on an object, ignored");
                return;
            }
            io::ErrorKind::BrokenPipe if object == CORE => Error::Disconnected,
            _ => Error::Pipewire {
                object,
                message: message.to_owned(),
                source,
            },
        };
        self.fatal.get_or_insert(error);
    }

    pub(crate) fn request(&mut self, request: Request) {
        match request {
            // at once, not with the writes: the bindings it changes are planned before them
            Request::Devices(wanted) => {
                debug!(wanted, "devices wanted");
                self.devices = wanted;
            }
            Request::Streams(wanted) => {
                debug!(wanted, "streams wanted");
                self.streams = wanted;
            }
            Request::Profiles(wanted) => {
                debug!(wanted, "profiles wanted");
                self.profiles = wanted;
                // read anew when wanted, and none of it kept when not
                for device in self.bound_devices.values_mut() {
                    device.profiles.clear();
                    device.profile = None;
                    device.profile_flags = None;
                    device.profiles_stale = wanted;
                }
            }
            Request::Command(command) => self.commands.push_back(command),
            Request::Stop => self.stop = true,
        }
    }

    pub(crate) fn take_fatal(&mut self) -> Option<Error> {
        self.fatal.take()
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stop
    }

    fn node_named(&self, name: &str) -> Option<u32> {
        self.nodes
            .iter()
            .find(|(_, node)| node.name.as_deref() == Some(name))
            .map(|(&id, _)| id)
    }

    /// What should be bound: the `default` metadata, the nodes it names as defaults, while the
    /// devices are wanted every sink and source, while the streams are every stream, and the devices
    /// of these nodes, and while profiles are wanted every sound card.
    fn wanted(&self) -> Wanted {
        let recording = self.recording();
        let mixed = self
            .nodes
            .iter()
            .filter(|(id, node)| match node.class {
                Class::Sink | Class::Source => self.devices,
                Class::Playback => self.streams,
                Class::Capture => self.streams && recording.contains(id),
                _ => false,
            })
            .map(|(&id, _)| id);
        let nodes: BTreeSet<u32> = [&self.defaults.sink, &self.defaults.source]
            .into_iter()
            .flatten()
            .filter_map(|name| self.node_named(name))
            .chain(mixed)
            .collect();
        let cards = self.cards.keys().copied().filter(|_| self.profiles);
        let devices = nodes
            .iter()
            .filter_map(|id| self.nodes.get(id)?.device)
            .chain(cards)
            .filter(|device| self.device_globals.contains(device))
            .collect();
        Wanted {
            metadata: self.metadata,
            nodes,
            devices,
        }
    }

    /// What the thread does after a turn of its loop, planned in the order that matters: the
    /// bindings first, then the route and profile reads, and the writes last, since a device
    /// that is being read again makes the writes to it wait.
    pub(crate) fn plan(&mut self) -> Plan {
        let bindings = self.plan_bindings();
        let enumerations = self.plan_enumerations();
        let profile_enumerations = self.plan_profile_enumerations();
        let writes = self.plan_writes();
        Plan {
            bindings,
            enumerations,
            profile_enumerations,
            writes,
            sync: self.wants_sync(),
        }
    }

    /// Decides what to bind and drop, and records the new bindings as loading.
    fn plan_bindings(&mut self) -> Bindings {
        let Wanted {
            metadata,
            nodes,
            devices,
        } = self.wanted();
        let mut bind = Objects::default();
        let mut unbind = Objects::default();

        if self.bound_metadata.map(|(id, _)| id) != metadata {
            unbind.metadata = self.bound_metadata.map(|(id, _)| id);
            bind.metadata = metadata;
            self.bound_metadata = metadata.map(|id| (id, Loading::Unsynced));
        }
        rebind(
            &mut self.bound_nodes,
            &nodes,
            &mut bind.nodes,
            &mut unbind.nodes,
        );
        rebind(
            &mut self.bound_devices,
            &devices,
            &mut bind.devices,
            &mut unbind.devices,
        );
        Bindings {
            dead: mem::take(&mut self.dead),
            bind,
            unbind,
        }
    }

    fn loadings(&mut self) -> impl Iterator<Item = &mut Loading> {
        self.bound_metadata
            .iter_mut()
            .map(|(_, loading)| loading)
            .chain(self.bound_nodes.values_mut().map(|node| &mut node.loading))
            .chain(
                self.bound_devices
                    .values_mut()
                    .map(|device| &mut device.loading),
            )
    }

    /// Whether to send a sync: something was bound since the last one, or the first two round
    /// trips aren't done. The first returns every global, the second what the objects bound
    /// during the first sent.
    pub(crate) fn wants_sync(&mut self) -> bool {
        let starting = !self.ready && self.round_trips < 2 && self.sync.is_none();
        starting || self.loadings().any(|loading| *loading == Loading::Unsynced)
    }

    /// Records the sync sent as `seq`: what was bound before it is loaded when it returns.
    pub(crate) fn syncing(&mut self, seq: i32) {
        self.sync = Some(seq);
        self.loadings().for_each(|loading| loading.synced(seq));
    }

    /// Whether a snapshot is complete: everything wanted is bound, and every bound object has been
    /// read.
    pub(crate) fn settled(&mut self) -> bool {
        let wanted = self.wanted();
        let bound = Wanted {
            metadata: self.bound_metadata.map(|(id, _)| id),
            nodes: self.bound_nodes.keys().copied().collect(),
            devices: self.bound_devices.keys().copied().collect(),
        };
        wanted == bound && self.loadings().all(|loading| *loading == Loading::Loaded)
    }

    /// True once, when the state is first complete: two round trips are done, and so are the
    /// objects bound meanwhile.
    pub(crate) fn take_ready(&mut self) -> bool {
        if self.ready || self.round_trips < 2 || self.sync.is_some() || !self.settled() {
            return false;
        }
        self.ready = true;
        true
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.ready
    }

    pub(crate) fn snapshot(&self) -> AudioState {
        AudioState {
            devices: self.devices(),
            streams: self.streams(),
            cards: self.cards(),
            uses: self.uses(),
        }
    }

    /// The capture streams linked to a source, oldest link first: a microphone, a camera, or a
    /// screen. A screen is a video source a client made (no `device.id`), and the application
    /// behind it is the stream that receives it, never the source's own client.
    fn uses(&self) -> Vec<Use> {
        // per stream: its first link's source and the oldest time a link of it was seen
        let mut linked: BTreeMap<u32, (u32, SystemTime)> = BTreeMap::new();
        for &Link { output, input, at } in self.links.values() {
            let (Some(source), Some(stream)) = (self.nodes.get(&output), self.nodes.get(&input))
            else {
                continue;
            };
            if !matches!(
                (source.class, stream.class),
                (Class::Source, Class::Capture) | (Class::Video, Class::VideoCapture)
            ) {
                continue;
            }
            linked
                .entry(input)
                .and_modify(|(_, started_at)| *started_at = (*started_at).min(at))
                .or_insert((output, at));
        }
        self.drop_relays(&mut linked);
        let mut uses: Vec<Use> = linked
            .into_iter()
            .filter_map(|(stream, (source, started_at))| {
                let (source, node) = (self.nodes.get(&source)?, self.nodes.get(&stream)?);
                let kind = match (source.class, source.device) {
                    (Class::Source, _) => UseKind::Microphone,
                    (_, Some(_)) => UseKind::Camera,
                    (_, None) => UseKind::Screen,
                };
                let app = node.label().unwrap_or_default();
                Some(Use {
                    id: NodeId(stream),
                    kind,
                    app_id: app.to_lowercase(),
                    app,
                    pid: node
                        .client
                        .and_then(|client| self.clients.get(&client).copied()),
                    device: match kind {
                        UseKind::Screen => String::new(),
                        _ => source.label_of_device().unwrap_or_default(),
                    },
                    started_at,
                })
            })
            .collect();
        uses.sort_by_key(|used| (used.started_at, used.id));
        uses
    }

    /// Removes the relays whose source something records: a capture stream that feeds a source
    /// of its own (the capture side of a loopback, a filter chain or an echo canceller) is no
    /// second recording while an application records that source. A relay nobody records stays,
    /// as the microphone is open into it.
    ///
    /// A relay and its source are nodes of one client; a source with a `device.id` is the relay's
    /// own only when that device is the one the relay records from (one client hosts the
    /// loopbacks of every headset). Relays go one at a time, lowest id first, so a chain resolves
    /// to its end and two relays that record each other's sources still leave one listed.
    fn drop_relays(&self, linked: &mut BTreeMap<u32, (u32, SystemTime)>) {
        let sources_fed_by = |stream: u32, source: u32| -> Vec<u32> {
            let (Some(node), Some(from)) = (self.nodes.get(&stream), self.nodes.get(&source))
            else {
                return Vec::new();
            };
            let Some(client) = node.client else {
                return Vec::new();
            };
            self.nodes
                .iter()
                .filter(|&(&id, own)| {
                    id != source
                        && own.class == Class::Source
                        && own.client == Some(client)
                        && own.device.is_none_or(|device| from.device == Some(device))
                })
                .map(|(&id, _)| id)
                .collect()
        };
        loop {
            let relay = linked.iter().find_map(|(&stream, &(source, _))| {
                if self.nodes.get(&stream)?.class != Class::Capture {
                    return None;
                }
                let fed = sources_fed_by(stream, source);
                linked
                    .iter()
                    .any(|(&other, &(from, _))| other != stream && fed.contains(&from))
                    .then_some(stream)
            });
            match relay {
                Some(stream) => linked.remove(&stream),
                None => return,
            };
        }
    }

    /// The cards that list profiles while profiles are wanted: Bluetooth ones first, then by
    /// description and name.
    fn cards(&self) -> Vec<Card> {
        if !self.profiles {
            return Vec::new();
        }
        let mut cards: Vec<(bool, Card)> = self
            .cards
            .iter()
            .filter_map(|(id, card)| {
                let device = self.bound_devices.get(id)?;
                if device.profiles.is_empty() {
                    return None;
                }
                Some((
                    card.bluetooth,
                    Card {
                        name: card.name.clone(),
                        description: card
                            .description
                            .clone()
                            .unwrap_or_else(|| card.name.clone()),
                        bluetooth_address: device.address.clone(),
                        profiles: device
                            .profiles
                            .iter()
                            .map(|choice| CardProfile {
                                name: choice.name.clone(),
                                description: choice.description.clone(),
                                available: !choice.unavailable,
                                active: device.profile == Some(choice.index),
                            })
                            .collect(),
                    },
                ))
            })
            .collect();
        cards.sort_by(|(a_bluetooth, a), (b_bluetooth, b)| {
            b_bluetooth
                .cmp(a_bluetooth)
                .then_with(|| a.description.cmp(&b.description))
                .then_with(|| a.name.cmp(&b.name))
        });
        cards.into_iter().map(|(_, card)| card).collect()
    }

    /// The sinks, then the sources, each sorted by name, and the default source's monitor when it
    /// is a sink's.
    fn devices(&self) -> Vec<Device> {
        let mut devices = Vec::new();
        for (class, direction, default) in [
            (
                Class::Sink,
                Direction::Output,
                self.defaults.sink.as_deref(),
            ),
            (
                Class::Source,
                Direction::Input,
                self.defaults.source.as_deref(),
            ),
        ] {
            let mut of_direction: Vec<Device> = self
                .nodes
                .iter()
                .filter(|(_, node)| node.class == class)
                .filter_map(|(&id, node)| {
                    let name = node.name.clone()?;
                    let bound = self.bound_nodes.get(&id);
                    let info = bound.and_then(|bound| bound.info.as_ref());
                    let channels = bound.and_then(|bound| bound.channels.as_ref());
                    Some(Device {
                        id: DeviceId::Node(NodeId(id)),
                        direction,
                        description: Self::describe(info, node, &name),
                        profile: info
                            .and_then(|info| info.profile.clone())
                            .unwrap_or_default(),
                        default: default == Some(name.as_str()),
                        unplugged: info.is_some_and(|info| self.unplugged(info)),
                        has_state: channels.is_some() && info.is_some(),
                        volume: channels.map_or(0.0, Channels::volume),
                        muted: bound.and_then(|bound| bound.mute).unwrap_or(false),
                        kind: info.map_or_else(DeviceKind::default, |info| info.kind(direction)),
                        bus: info.map_or_else(DeviceBus::default, |info| info.bus),
                        icon_name: info
                            .and_then(|info| info.icon_name.clone())
                            .unwrap_or_default(),
                        bluetooth_address: info.and_then(|info| info.bluetooth_address.clone()),
                        ports: info
                            .filter(|_| channels.is_some())
                            .map(|info| self.ports(info))
                            .unwrap_or_default(),
                        name,
                    })
                })
                .collect();
            if direction == Direction::Input
                && let Some(id) = default.and_then(|name| self.node_named(name))
                && self.monitored(id)
                && let Some(node) = self.nodes.get(&id)
                && let Some(name) = node.name.as_deref()
            {
                let bound = self.bound_nodes.get(&id);
                let info = bound.and_then(|bound| bound.info.as_ref());
                let channels = bound.and_then(|bound| bound.monitor.as_ref());
                of_direction.push(Device {
                    id: DeviceId::Monitor(NodeId(id)),
                    name: format!("{name}{MONITOR_SUFFIX}"),
                    direction,
                    description: Self::describe(info, node, name),
                    profile: info
                        .and_then(|info| info.profile.clone())
                        .unwrap_or_default(),
                    default: true,
                    unplugged: false,
                    has_state: channels.is_some() && info.is_some(),
                    volume: channels.map_or(0.0, Channels::volume),
                    muted: bound.and_then(|bound| bound.monitor_mute).unwrap_or(false),
                    kind: info.map_or_else(DeviceKind::default, |info| info.kind(direction)),
                    bus: info.map_or_else(DeviceBus::default, |info| info.bus),
                    icon_name: info
                        .and_then(|info| info.icon_name.clone())
                        .unwrap_or_default(),
                    bluetooth_address: info.and_then(|info| info.bluetooth_address.clone()),
                    ports: Vec::new(),
                });
            }
            of_direction.sort_by(|a, b| a.name.cmp(&b.name));
            devices.extend(of_direction);
        }
        devices
    }

    fn describe(info: Option<&NodeInfo>, node: &NodeGlobal, name: &str) -> String {
        info.and_then(|info| info.description.clone())
            .or_else(|| node.description.clone())
            .unwrap_or_else(|| name.to_owned())
    }

    /// Whether the node's port is unplugged: its active route says so, or it has none and every
    /// route that could serve it says so. WirePlumber activates no route for a port that isn't
    /// there, so a device with nothing plugged in lists no route at all.
    fn unplugged(&self, info: &NodeInfo) -> bool {
        let (Some(device), Some(route_device)) = (info.device, info.route_device) else {
            return false;
        };
        let Some(device) = self.bound_devices.get(&device) else {
            return false;
        };
        if let Some(route) = device.routes.get(&route_device) {
            return route.unavailable;
        }
        let mut serving = device
            .choices
            .iter()
            .filter(|choice| choice.devices.contains(&route_device))
            .peekable();
        serving.peek().is_some() && serving.all(|choice| choice.unavailable)
    }

    /// The routes of the node's card that serve its card profile device, in the card's order.
    fn ports(&self, info: &NodeInfo) -> Vec<Port> {
        let (Some(device), Some(route_device)) = (info.device, info.route_device) else {
            return Vec::new();
        };
        let Some(device) = self.bound_devices.get(&device) else {
            return Vec::new();
        };
        let active = device.routes.get(&route_device);
        device
            .choices
            .iter()
            .filter(|choice| choice.devices.contains(&route_device))
            .filter_map(|choice| {
                let (index, id) = (choice.index?, choice.name.clone()?);
                let active = active.filter(|route| route.index == index);
                Some(Port {
                    description: choice.description.clone().unwrap_or_else(|| id.clone()),
                    id,
                    unplugged: active.map_or(choice.unavailable, |route| route.unavailable),
                    active: active.is_some(),
                })
            })
            .collect()
    }

    /// The bound playing streams whose volume is known, and the capture streams recording, oldest
    /// first: by `object.serial`, since PipeWire hands a freed global id out again.
    fn streams(&self) -> Vec<Stream> {
        let recording = self.recording();
        let mut streams: Vec<(Option<u64>, Stream)> = self
            .nodes
            .iter()
            .filter_map(|(&id, node)| {
                let direction = match node.class {
                    Class::Playback => Direction::Output,
                    Class::Capture if recording.contains(&id) => Direction::Input,
                    _ => return None,
                };
                let bound = self.bound_nodes.get(&id);
                let channels = bound.and_then(|bound| bound.channels.as_ref());
                if direction == Direction::Output && channels.is_none() {
                    return None;
                }
                let info = bound.and_then(|bound| bound.info.as_ref());
                Some((
                    node.serial,
                    Stream {
                        id: NodeId(id),
                        serial: node.serial,
                        direction,
                        app: info
                            .and_then(|info| info.app.clone())
                            .or_else(|| node.label())
                            .unwrap_or_default(),
                        media: info.and_then(|info| info.media.clone()).unwrap_or_default(),
                        has_state: channels.is_some(),
                        volume: channels.map_or(0.0, Channels::volume),
                        muted: bound.and_then(|bound| bound.mute).unwrap_or(false),
                    },
                ))
            })
            .collect();
        // a node without a serial comes after those with one, by id
        streams.sort_by_key(|(serial, stream)| (serial.is_none(), *serial, stream.id));
        streams.into_iter().map(|(_, stream)| stream).collect()
    }

    /// The capture streams linked to a source: a sink's monitor isn't a microphone.
    fn recording(&self) -> BTreeSet<u32> {
        let class = |id: &u32| self.nodes.get(id).map(|node| node.class);
        self.links
            .values()
            .filter(|link| {
                class(&link.output) == Some(Class::Source)
                    && class(&link.input) == Some(Class::Capture)
            })
            .map(|link| link.input)
            .collect()
    }

    /// Whether `id` is the default source and a sink, recorded from its monitor.
    fn monitored(&self, id: u32) -> bool {
        let source = self.defaults.source.as_deref();
        source.and_then(|name| self.node_named(name)) == Some(id)
            && self
                .nodes
                .get(&id)
                .is_some_and(|node| node.class == Class::Sink)
    }

    /// Turns the queued commands into writes, and the volumes and mutes that waited for their
    /// device into writes once it's read. A command replaces a value of its kind that waits for
    /// the device: it's newer.
    fn plan_writes(&mut self) -> Vec<Write> {
        let mut writes = Vec::new();
        while let Some(command) = self.commands.pop_front() {
            debug!(?command, "command");
            writes.extend(match command {
                Command::SetVolume { node, volume } => match (node, volume::clamped(volume)) {
                    (_, None) => {
                        warn!(?command, "a volume that isn't a number, ignored");
                        None
                    }
                    (DeviceId::Node(NodeId(id)), Some(volume)) => {
                        if let Some(bound) = self.bound_nodes.get_mut(&id) {
                            bound.queued_volume = None;
                        }
                        self.plan_volume(id, volume)
                    }
                    (DeviceId::Monitor(NodeId(id)), Some(volume)) => {
                        self.plan_monitor_volume(id, volume)
                    }
                },
                Command::SetMuted { node, muted } => match node {
                    DeviceId::Node(NodeId(id)) => {
                        if let Some(bound) = self.bound_nodes.get_mut(&id) {
                            bound.queued_mute = None;
                        }
                        self.plan_mute(id, muted)
                    }
                    DeviceId::Monitor(NodeId(id)) => self.plan_monitor_mute(id, muted),
                },
                Command::SetDefault { direction, name } => self.plan_default(direction, &name),
                Command::SetProfile { card, profile } => self.plan_profile(&card, &profile),
                Command::SetPort { node, port } => self.plan_port(node.0, &port),
            });
        }
        let queued: Vec<(u32, Option<f32>, Option<bool>)> = self
            .bound_nodes
            .iter_mut()
            .filter(|(_, node)| node.queued_volume.is_some() || node.queued_mute.is_some())
            .map(|(&id, node)| (id, node.queued_volume.take(), node.queued_mute.take()))
            .collect();
        for (id, volume, muted) in queued {
            writes.extend(volume.and_then(|volume| self.plan_volume(id, volume)));
            writes.extend(muted.and_then(|muted| self.plan_mute(id, muted)));
        }
        writes
    }

    /// The write that makes `profile` the profile of the card named `card`: both are looked up in
    /// what PipeWire listed, which exists only while profiles are wanted. The profile the card
    /// shows isn't compared: a switch in flight has changed it already, and the session manager
    /// ignores a request for the profile it has.
    fn plan_profile(&self, card: &str, profile: &str) -> Option<Write> {
        let Some((&id, _)) = self.cards.iter().find(|(_, global)| global.name == card) else {
            warn!(card, "no such card, the profile is ignored");
            return None;
        };
        let Some(device) = self.bound_devices.get(&id) else {
            warn!(
                card,
                "a card whose profiles aren't read, the profile is ignored"
            );
            return None;
        };
        let Some(choice) = device.profiles.iter().find(|choice| choice.name == profile) else {
            warn!(card, profile, "no such profile, ignored");
            return None;
        };
        Some(Write::Profile {
            device: id,
            index: choice.index,
        })
    }

    /// The write that makes the route `port` of the node's card the one its card profile device
    /// uses, the route's volume and mute left to it. The ports are looked up in what PipeWire
    /// listed, so one asked for while the device is read again isn't known and is ignored.
    fn plan_port(&mut self, id: u32, port: &str) -> Option<Write> {
        let info = self.bound_nodes.get(&id)?.info.as_ref();
        let (Some(device_id), Some(route_device)) =
            info.map(|info| (info.device, info.route_device))?
        else {
            warn!(id, port, "not a node of a card, the port is ignored");
            return None;
        };
        let device = self.bound_devices.get_mut(&device_id)?;
        let Some(choice) = device.choices.iter().find(|choice| {
            choice.name.as_deref() == Some(port) && choice.devices.contains(&route_device)
        }) else {
            warn!(id, port, "no such port, ignored");
            return None;
        };
        let (Some(index), unavailable) = (choice.index, choice.unavailable) else {
            warn!(id, port, "no such port, ignored");
            return None;
        };
        let active = device.routes.get(&route_device);
        if active.is_some_and(|route| route.index == index) {
            debug!(id, port, "already the port in use");
            return None;
        }
        if unavailable {
            warn!(id, port, "an unplugged port, ignored");
            return None;
        }
        device.loading = Loading::Unsynced;
        Some(Write::Port {
            device: device_id,
            index,
            route_device,
        })
    }

    /// Names `name` as the default the user chose; WirePlumber makes it the default and says so.
    fn plan_default(&self, direction: Direction, name: &str) -> Option<Write> {
        if self.node_named(name).is_none() {
            debug!(name, "no such node, the default is ignored");
            return None;
        }
        let Some((metadata, _)) = self.bound_metadata else {
            debug!(name, "no default metadata, the default is ignored");
            return None;
        };
        Some(Write::Metadata {
            metadata,
            key: match direction {
                Direction::Output => CONFIGURED_SINK,
                Direction::Input => CONFIGURED_SOURCE,
            },
            value: serde_json::json!({ "name": name }).to_string(),
        })
    }

    fn plan_volume(&mut self, id: u32, volume: f32) -> Option<Write> {
        let Some(node) = self.bound_nodes.get_mut(&id) else {
            debug!(id, "not a bound node, the volume is ignored");
            return None;
        };
        let info = node.info.as_ref()?;
        let device = info
            .device
            .and_then(|device| self.bound_devices.get(&device));
        match target(info, device) {
            Target::Node => {
                let channels = node.channels.as_ref()?;
                let volumes = channels.scaled(volume);
                volume::significant(channels.volumes(), &volumes, None).then_some(Write::Node {
                    node: id,
                    change: Change::Volumes(volumes),
                })
            }
            Target::Unknown => {
                debug!(id, volume, "queued until the device is read");
                node.queued_volume = Some(volume);
                None
            }
            Target::Route {
                device,
                route_device,
            } => {
                let bound = self.bound_devices.get_mut(&device)?;
                let route = bound.routes.get(&route_device)?;
                let channels = route.channels.as_ref()?;
                let volume = volume::stepped(channels.volume(), volume, route.step);
                let volumes = channels.scaled(volume);
                if !volume::significant(channels.volumes(), &volumes, route.step) {
                    debug!(
                        id,
                        volume,
                        step = route.step,
                        "below the volume step, skipped"
                    );
                    return None;
                }
                let index = route.index;
                bound.loading = Loading::Unsynced;
                Some(Write::Route {
                    device,
                    index,
                    route_device,
                    change: Change::Volumes(volumes),
                })
            }
        }
    }

    fn plan_monitor_volume(&self, id: u32, volume: f32) -> Option<Write> {
        if !self.monitored(id) {
            debug!(
                id,
                "not the default source's monitor, the volume is ignored"
            );
            return None;
        }
        let channels = self.bound_nodes.get(&id)?.monitor.as_ref()?;
        let volumes = channels.scaled(volume);
        volume::significant(channels.volumes(), &volumes, None).then_some(Write::Node {
            node: id,
            change: Change::MonitorVolumes(volumes),
        })
    }

    fn plan_monitor_mute(&self, id: u32, muted: bool) -> Option<Write> {
        if !self.monitored(id) {
            debug!(id, "not the default source's monitor, the mute is ignored");
            return None;
        }
        let node = self.bound_nodes.get(&id)?;
        (node.monitor_mute != Some(muted)).then_some(Write::Node {
            node: id,
            change: Change::MonitorMute(muted),
        })
    }

    fn plan_mute(&mut self, id: u32, muted: bool) -> Option<Write> {
        let Some(node) = self.bound_nodes.get_mut(&id) else {
            debug!(id, "not a bound node, the mute is ignored");
            return None;
        };
        let info = node.info.as_ref()?;
        let device = info
            .device
            .and_then(|device| self.bound_devices.get(&device));
        match target(info, device) {
            Target::Node => (node.mute != Some(muted)).then_some(Write::Node {
                node: id,
                change: Change::Mute(muted),
            }),
            Target::Unknown => {
                debug!(id, muted, "queued until the device is read");
                node.queued_mute = Some(muted);
                None
            }
            Target::Route {
                device,
                route_device,
            } => {
                let bound = self.bound_devices.get_mut(&device)?;
                let route = bound.routes.get(&route_device)?;
                if route.mute == Some(muted) {
                    return None;
                }
                let index = route.index;
                bound.loading = Loading::Unsynced;
                Some(Write::Route {
                    device,
                    index,
                    route_device,
                    change: Change::Mute(muted),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::HashMap;

    use super::*;
    use crate::volume::to_linear;

    const SINK: u32 = 40;
    const SOURCE: u32 = 41;
    const OTHER_SINK: u32 = 42;
    const CARD: u32 = 30;
    const METADATA: u32 = 20;

    fn props<'a>(pairs: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<&'a str> {
        let map: HashMap<String, &'a str> = pairs
            .iter()
            .map(|&(key, value)| (key.to_owned(), value))
            .collect();
        move |key| map.get(key).copied()
    }

    fn node_global(name: &str, device: Option<u32>) -> NodeGlobal {
        NodeGlobal {
            name: Some(name.to_owned()),
            description: Some(format!("{name} description")),
            device,
            class: Class::Sink,
            ..NodeGlobal::default()
        }
    }

    fn json(name: &str) -> String {
        format!(r#"{{"name":"{name}"}}"#)
    }

    fn set_default(model: &mut Model, key: &str, name: &str) {
        model.metadata_property(CORE, Some(key), Some(JSON), Some(&json(name)));
    }

    fn volume_props(volume: f32, mute: bool) -> pod::Props {
        pod::Props {
            volumes: Some(vec![to_linear(volume); 2]),
            mute: Some(mute),
            ..pod::Props::default()
        }
    }

    /// Drives one turn of the thread without PipeWire: the plan the thread carries out, and the
    /// sync it ends with.
    fn plan_turn(model: &mut Model, seq: &mut i32) -> Plan {
        let plan = model.plan();
        sync(model, seq);
        plan
    }

    /// [`plan_turn`] for its bindings.
    fn turn(model: &mut Model, seq: &mut i32) -> Bindings {
        plan_turn(model, seq).bindings
    }

    /// The flags of a device's `Route` or `Profile` param, with no enumeration listed.
    fn listed(param: u32) -> ParamFlags {
        ParamFlags {
            param,
            enumerated: 0,
        }
    }

    /// Sends a sync when the model wants one, as the end of a turn does; returns the latest seq.
    fn sync(model: &mut Model, seq: &mut i32) -> i32 {
        if model.wants_sync() {
            *seq += 1;
            model.syncing(*seq);
        }
        *seq
    }

    const SERIAL: u32 = pipewire::spa::sys::SPA_PARAM_INFO_SERIAL;
    const READ_WRITE: u32 = READABLE | pipewire::spa::sys::SPA_PARAM_INFO_WRITE;

    /// What follows a route write on a PipeWire whose session manager exports the card: the sync
    /// sent after the write returns after the device's info, which flips the `Route` param's
    /// serial to `serial`, and no route; the routes are read again, and the sync sent after that
    /// request returns after them.
    fn device_answers(
        model: &mut Model,
        seq: &mut i32,
        device: u32,
        serial: u32,
        routes: impl FnOnce(&mut Model),
    ) {
        let write = sync(model, seq);
        model.device_info(device, Some(listed(READ_WRITE | serial)));
        model.sync_done(write);
        assert_eq!(model.plan_enumerations(), [device]);
        let read = sync(model, seq);
        routes(model);
        model.sync_done(read);
        assert!(model.settled());
    }

    /// A model past startup, with a null sink and source (no device) as the headless session has.
    fn ready_model() -> Model {
        let mut model = Model::default();
        let mut seq = 0;
        turn(&mut model, &mut seq);
        model.global_added(Global::Metadata {
            id: METADATA,
            name: Some("default".to_owned()),
        });
        model.global_added(Global::Node {
            id: SINK,
            node: NodeGlobal {
                class: Class::Sink,
                ..node_global("sink", None)
            },
        });
        model.global_added(Global::Node {
            id: SOURCE,
            node: NodeGlobal {
                class: Class::Source,
                ..node_global("source", None)
            },
        });
        model.sync_done(seq);
        turn(&mut model, &mut seq);
        set_default(&mut model, DEFAULT_SINK, "sink");
        set_default(&mut model, DEFAULT_SOURCE, "source");
        model.sync_done(seq);
        turn(&mut model, &mut seq);
        for id in [SINK, SOURCE] {
            model.node_info(id, NodeInfo::default());
            model.node_props(id, &volume_props(0.5, false));
        }
        model.node_props(
            SINK,
            &pod::Props {
                monitor_volumes: Some(vec![to_linear(0.3); 2]),
                monitor_mute: Some(true),
                ..pod::Props::default()
            },
        );
        model.sync_done(seq);
        assert!(model.take_ready());
        model
    }

    #[test]
    fn a_default_is_read_from_json_typed_as_such() {
        assert_eq!(
            default_name(Some(JSON), Some(r#"{"name":"alsa_output.pci"}"#)),
            Some("alsa_output.pci".to_owned())
        );
        assert_eq!(
            default_name(Some(JSON), Some(r#"{ "name": "x", "other": 1 }"#)),
            Some("x".to_owned())
        );
        assert_eq!(default_name(Some(JSON), None), None);
        assert_eq!(default_name(None, Some(r#"{"name":"x"}"#)), None);
        assert_eq!(default_name(Some(JSON), Some("{ name = x }")), None);
        assert_eq!(default_name(Some(JSON), Some(r#"{"nom":"x"}"#)), None);
        assert_eq!(default_name(Some(JSON), Some(r#""x""#)), None);
    }

    #[test]
    fn node_properties_are_read() {
        let info = NodeInfo::read(props(&[
            ("node.nick", "Speakers"),
            ("device.id", "30"),
            ("card.profile.device", "2"),
            ("device.profile.pro", "true"),
        ]));
        assert_eq!(
            info,
            NodeInfo {
                description: Some("Speakers".to_owned()),
                device: Some(30),
                route_device: Some(2),
                pro_audio: true,
                ..NodeInfo::default()
            }
        );
        let info = NodeInfo::read(props(&[("device.id", "x"), ("card.profile.device", "")]));
        assert_eq!(info, NodeInfo::default());
    }

    fn device_with_route(route_device: i32) -> BoundDevice {
        let route = Route {
            index: 7,
            channels: Channels::read(&[1.0, 1.0], None),
            mute: Some(false),
            step: None,
            unavailable: false,
        };
        BoundDevice {
            loading: Loading::Loaded,
            routes: BTreeMap::from([(route_device, route)]),
            ..BoundDevice::default()
        }
    }

    fn device_info(route_device: Option<i32>, pro_audio: bool) -> NodeInfo {
        NodeInfo {
            device: Some(CARD),
            route_device,
            pro_audio,
            ..NodeInfo::default()
        }
    }

    #[test]
    fn the_volume_lives_on_the_route_of_a_device_node() {
        let device = device_with_route(1);
        assert_eq!(
            target(&device_info(Some(1), false), Some(&device)),
            Target::Route {
                device: CARD,
                route_device: 1
            }
        );
    }

    #[test]
    fn the_volume_lives_on_the_node_otherwise() {
        let device = device_with_route(1);
        // pro-audio nodes have no routes with volumes of their own
        assert_eq!(
            target(&device_info(Some(1), true), Some(&device)),
            Target::Node
        );
        // no card profile device
        assert_eq!(
            target(&device_info(None, false), Some(&device)),
            Target::Node
        );
        // no route for it
        assert_eq!(
            target(&device_info(Some(2), false), Some(&device)),
            Target::Node
        );
        // a node without a device, such as a null sink
        assert_eq!(target(&NodeInfo::default(), None), Target::Node);
        // a device that isn't in the registry
        assert_eq!(target(&device_info(Some(1), false), None), Target::Node);
        // a route without a volume
        let mut silent = device_with_route(1);
        if let Some(route) = silent.routes.get_mut(&1) {
            route.channels = None;
        }
        assert_eq!(
            target(&device_info(Some(1), false), Some(&silent)),
            Target::Node
        );
    }

    #[test]
    fn a_device_not_read_yet_leaves_the_target_open() {
        let mut device = device_with_route(1);
        device.loading = Loading::Syncing(3);
        assert_eq!(
            target(&device_info(Some(1), false), Some(&device)),
            Target::Unknown
        );
    }

    #[test]
    fn ready_after_two_round_trips_and_what_they_bound() {
        let mut model = Model::default();
        let mut seq = 0;
        assert_eq!(turn(&mut model, &mut seq), Bindings::default());
        assert_eq!(seq, 1, "the first round trip starts at once");
        model.global_added(Global::Metadata {
            id: METADATA,
            name: Some("default".to_owned()),
        });
        model.global_added(Global::Node {
            id: SINK,
            node: node_global("sink", None),
        });
        model.sync_done(1);
        assert!(!model.take_ready());

        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.bind.metadata, Some(METADATA));
        assert_eq!(seq, 2);
        set_default(&mut model, DEFAULT_SINK, "sink");
        model.sync_done(2);
        assert!(
            !model.take_ready(),
            "the sink is still to be bound and read"
        );

        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.bind.nodes, [SINK]);
        assert_eq!(seq, 3);
        model.node_info(SINK, NodeInfo::default());
        model.node_props(SINK, &volume_props(0.5, false));
        assert!(!model.take_ready());
        model.sync_done(3);
        assert!(model.take_ready());
        assert!(!model.take_ready(), "ready is reported once");

        let state = model.snapshot();
        let sink = state.default_output().unwrap();
        assert_eq!(sink.id, DeviceId::Node(NodeId(SINK)));
        assert_eq!(sink.name, "sink");
        assert!(sink.default && sink.has_state);
        assert_eq!(sink.description, "sink description");
        assert!((sink.volume - 0.5).abs() < 1e-5);
        assert!(!sink.muted);
        assert_eq!(state.default_input(), None);
    }

    #[test]
    fn without_defaults_it_is_ready_after_two_round_trips() {
        let mut model = Model::default();
        let mut seq = 0;
        turn(&mut model, &mut seq);
        model.sync_done(seq);
        turn(&mut model, &mut seq);
        assert_eq!(seq, 2);
        model.sync_done(seq);
        assert!(model.take_ready());
        assert_eq!(model.snapshot(), AudioState::default());
    }

    #[test]
    fn a_default_named_before_its_node_appears_is_bound_when_it_does() {
        let mut model = ready_model();
        let mut seq = 10;
        set_default(&mut model, DEFAULT_SINK, "later");
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.unbind.nodes, [SINK]);
        assert_eq!(bindings.bind.nodes, Vec::<u32>::new());
        assert_eq!(model.snapshot().default_output(), None);

        model.global_added(Global::Node {
            id: OTHER_SINK,
            node: node_global("later", None),
        });
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.bind.nodes, [OTHER_SINK]);
        model.node_info(OTHER_SINK, NodeInfo::default());
        model.node_props(OTHER_SINK, &volume_props(0.25, true));
        assert!(!model.settled(), "a snapshot waits for the new node");
        model.sync_done(seq);
        assert!(model.settled());
        let snapshot = model.snapshot();
        let sink = snapshot.default_output().unwrap();
        assert_eq!(
            (sink.id, sink.muted),
            (DeviceId::Node(NodeId(OTHER_SINK)), true)
        );
    }

    #[test]
    fn a_removed_node_is_dropped_before_its_id_is_bound_again() {
        let mut model = ready_model();
        let mut seq = 10;
        model.global_removed(SINK);
        model.global_added(Global::Node {
            id: SINK,
            node: node_global("sink", None),
        });
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.dead.nodes, [SINK]);
        assert_eq!(bindings.bind.nodes, [SINK]);
        assert_eq!(bindings.unbind.nodes, Vec::<u32>::new());
    }

    #[test]
    fn a_removed_metadata_clears_the_defaults() {
        let mut model = ready_model();
        let mut seq = 10;
        model.global_removed(METADATA);
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.dead.metadata, Some(METADATA));
        assert_eq!(bindings.unbind.nodes, [SINK, SOURCE]);
        let state = model.snapshot();
        assert_eq!(
            (state.default_output(), state.default_input()),
            (None, None)
        );
    }

    const STREAM: u32 = 50;
    const RECORDER: u32 = 51;
    const LINK: u32 = 60;

    fn stream_global(class: Class, app: &str) -> NodeGlobal {
        NodeGlobal {
            class,
            app: Some(app.to_owned()),
            ..node_global(app, None)
        }
    }

    /// Wants every device and every stream, or none.
    fn mix(model: &mut Model, wanted: bool) {
        model.request(Request::Devices(wanted));
        model.request(Request::Streams(wanted));
    }

    /// The ready model with another sink on the card, and an application playing.
    fn mixer_model() -> Model {
        let mut model = ready_model();
        model.global_added(Global::Device { id: CARD });
        model.global_added(Global::Node {
            id: OTHER_SINK,
            node: NodeGlobal {
                class: Class::Sink,
                ..node_global("hdmi", Some(CARD))
            },
        });
        model.global_added(Global::Node {
            id: STREAM,
            node: stream_global(Class::Playback, "Firefox"),
        });
        model
    }

    #[test]
    fn the_devices_and_the_streams_are_bound_on_their_own_until_they_go() {
        let mut model = mixer_model();
        let mut seq = 10;
        assert_eq!(turn(&mut model, &mut seq).bind, Objects::default());

        model.request(Request::Devices(true));
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.bind.nodes, [OTHER_SINK]);
        assert_eq!(bindings.bind.devices, [CARD]);
        assert!(!model.settled());

        model.request(Request::Streams(true));
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.bind.nodes, [STREAM]);

        model.request(Request::Devices(false));
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.unbind.nodes, [OTHER_SINK]);
        assert_eq!(bindings.unbind.devices, [CARD]);

        model.request(Request::Streams(false));
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.unbind.nodes, [STREAM]);
        assert!(model.settled());
    }

    #[test]
    fn a_port_nothing_routes_through_is_unplugged_when_every_route_serving_it_says_so() {
        let mut model = mixer_model();
        let mut seq = 10;
        mix(&mut model, true);
        turn(&mut model, &mut seq);
        model.node_info(
            OTHER_SINK,
            NodeInfo::read(props(&[
                ("device.id", "30"),
                ("card.profile.device", "3"),
                ("device.profile.description", "HDMI / DisplayPort 3 Output"),
            ])),
        );
        model.node_props(OTHER_SINK, &volume_props(1.0, false));
        let choice = |unavailable| pod::RouteChoice {
            devices: vec![3],
            unavailable,
            ..pod::RouteChoice::default()
        };
        model.device_route_choice(CARD, 0, choice(true));
        model.sync_done(seq);
        let hdmi_unplugged = |model: &Model| {
            model
                .snapshot()
                .devices
                .iter()
                .find(|sink| sink.name == "hdmi")
                .map(|sink| sink.unplugged)
        };
        assert_eq!(hdmi_unplugged(&model), Some(true));

        model.device_route_choice(CARD, 1, choice(false));
        assert_eq!(hdmi_unplugged(&model), Some(false));
    }

    #[test]
    fn a_mixer_shows_profiles_unplugged_ports_and_streams() {
        let mut model = mixer_model();
        let mut seq = 10;
        mix(&mut model, true);
        turn(&mut model, &mut seq);
        model.node_info(
            OTHER_SINK,
            NodeInfo::read(props(&[
                ("device.id", "30"),
                ("card.profile.device", "3"),
                ("device.profile.description", "HDMI / DisplayPort 3 Output"),
            ])),
        );
        model.node_props(OTHER_SINK, &volume_props(1.0, false));
        model.device_route(
            CARD,
            0,
            pod::Route {
                index: 5,
                device: 3,
                props: None,
                unavailable: true,
            },
        );
        model.node_info(
            STREAM,
            NodeInfo::read(props(&[
                ("application.name", "Firefox"),
                ("media.name", "A video"),
            ])),
        );
        model.node_props(STREAM, &volume_props(0.25, true));
        model.sync_done(seq);
        assert!(model.settled());

        let state = model.snapshot();
        let sinks: Vec<(&str, &str, bool)> = state
            .devices
            .iter()
            .filter(|device| device.direction == Direction::Output)
            .map(|sink| (sink.name.as_str(), sink.profile.as_str(), sink.unplugged))
            .collect();
        assert_eq!(
            sinks,
            [
                ("hdmi", "HDMI / DisplayPort 3 Output", true),
                ("sink", "", false)
            ]
        );
        assert_eq!(
            state
                .devices
                .iter()
                .filter(|device| device.direction == Direction::Input)
                .count(),
            1
        );
        let stream = &state.streams[0];
        assert_eq!(
            (stream.direction, stream.has_state),
            (Direction::Output, true)
        );
        assert_eq!(
            (stream.id, stream.app.as_str(), stream.media.as_str()),
            (NodeId(STREAM), "Firefox", "A video")
        );
        assert!((stream.volume - 0.25).abs() < 1e-5);
        assert!(stream.muted);
        let writes = {
            model.commands.push_back(Command::SetMuted {
                node: DeviceId::Node(NodeId(STREAM)),
                muted: false,
            });
            model.plan_writes()
        };
        assert_eq!(
            writes,
            [Write::Node {
                node: STREAM,
                change: Change::Mute(false)
            }]
        );
    }

    #[test]
    fn streams_are_oldest_first_by_serial_not_by_global_id() {
        let mut model = mixer_model();
        let mut seq = 10;
        // PipeWire hands a freed id out again: the newer stream has the lower id
        for (id, serial) in [(45, Some(9)), (44, Some(7)), (STREAM + 1, None)] {
            model.global_added(Global::Node {
                id,
                node: NodeGlobal {
                    serial,
                    ..stream_global(Class::Playback, "other")
                },
            });
        }
        model.global_added(Global::Node {
            id: STREAM,
            node: NodeGlobal {
                serial: Some(8),
                ..stream_global(Class::Playback, "Firefox")
            },
        });
        mix(&mut model, true);
        turn(&mut model, &mut seq);
        for id in [45, 44, STREAM, STREAM + 1] {
            model.node_props(id, &volume_props(0.5, false));
        }
        let ids: Vec<u32> = model.snapshot().streams.iter().map(|s| s.id.0).collect();
        assert_eq!(
            ids,
            [44, STREAM, 45, STREAM + 1],
            "by serial, then without one"
        );
    }

    #[test]
    fn a_node_reads_its_serial() {
        let node = NodeGlobal::read(props(&[("object.serial", "812")]));
        assert_eq!(node.serial, Some(812));
        assert_eq!(
            NodeGlobal::read(props(&[("object.serial", "x")])).serial,
            None
        );
    }

    #[test]
    fn streams_are_listed_only_for_a_mixer() {
        let model = mixer_model();
        let state = model.snapshot();
        assert_eq!(state.streams, []);
        assert_eq!(state.devices.len(), 3);
    }

    #[test]
    fn a_microphone_linked_to_a_capture_stream_is_recording() {
        let mut model = mixer_model();
        let recording = |model: &Model| -> Vec<(String, bool)> {
            model
                .snapshot()
                .streams
                .into_iter()
                .filter(|stream| stream.direction == Direction::Input)
                .map(|stream| (stream.app, stream.has_state))
                .collect()
        };
        model.global_added(Global::Node {
            id: RECORDER,
            node: stream_global(Class::Capture, "Meeting"),
        });
        assert_eq!(recording(&model), []);
        // a sink's monitor recorded, as by OBS, isn't a microphone
        model.global_added(Global::Link {
            id: LINK,
            output: SINK,
            input: RECORDER,
        });
        assert_eq!(recording(&model), []);
        model.global_added(Global::Link {
            id: LINK + 1,
            output: SOURCE,
            input: RECORDER,
        });
        model.global_added(Global::Link {
            id: LINK + 2,
            output: SOURCE,
            input: RECORDER,
        });
        assert_eq!(recording(&model), [("Meeting".to_owned(), false)]);
        model.global_removed(LINK + 1);
        model.global_removed(LINK + 2);
        assert_eq!(recording(&model), []);
    }

    #[test]
    fn a_mixer_binds_a_recording_stream_and_knows_its_volume() {
        let mut model = mixer_model();
        let mut seq = 10;
        mix(&mut model, true);
        model.global_added(Global::Node {
            id: RECORDER,
            node: stream_global(Class::Capture, "Meeting"),
        });
        assert!(!turn(&mut model, &mut seq).bind.nodes.contains(&RECORDER));
        model.global_added(Global::Link {
            id: LINK,
            output: SOURCE,
            input: RECORDER,
        });
        assert!(turn(&mut model, &mut seq).bind.nodes.contains(&RECORDER));
        model.node_props(RECORDER, &volume_props(0.6, false));
        let state = model.snapshot();
        let stream = state
            .streams
            .iter()
            .find(|stream| stream.id == NodeId(RECORDER))
            .unwrap();
        assert!(stream.has_state && (stream.volume - 0.6).abs() < 1e-5);
    }

    const CAMERA: u32 = 70;
    const PORTAL: u32 = 71;
    const VIDEO_STREAM: u32 = 72;
    const CLIENT: u32 = 90;

    fn video_source(name: &str, device: Option<u32>) -> NodeGlobal {
        NodeGlobal {
            class: Class::Video,
            ..node_global(name, device)
        }
    }

    fn link(model: &mut Model, id: u32, output: u32, input: u32, at: SystemTime) {
        model.global_added_at(Global::Link { id, output, input }, at);
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    /// The ready model with a camera, a portal's screen source, and a receiver of each.
    fn capture_model() -> Model {
        let mut model = ready_model();
        model.global_added(Global::Node {
            id: CAMERA,
            node: video_source("v4l2_input.camera", Some(5)),
        });
        model.global_added(Global::Node {
            id: PORTAL,
            node: NodeGlobal {
                client: Some(CLIENT),
                ..video_source("xdpw-stream", None)
            },
        });
        model.global_added(Global::Node {
            id: VIDEO_STREAM,
            node: stream_global(Class::VideoCapture, "Meeting"),
        });
        model.global_added(Global::Node {
            id: RECORDER,
            node: stream_global(Class::Capture, "Meeting"),
        });
        model
    }

    fn kinds(model: &Model) -> Vec<(u32, UseKind)> {
        model
            .snapshot()
            .uses
            .iter()
            .map(|used| (used.id.0, used.kind))
            .collect()
    }

    #[test]
    fn a_microphone_stream_is_a_use_and_a_monitor_stream_is_not() {
        let mut model = capture_model();
        link(&mut model, LINK, SINK, RECORDER, at(1));
        assert_eq!(kinds(&model), [], "a sink's monitor isn't a microphone");
        link(&mut model, LINK + 1, SOURCE, RECORDER, at(2));
        let uses = model.snapshot().uses;
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].kind, UseKind::Microphone);
        assert_eq!(uses[0].app, "Meeting");
        assert_eq!(uses[0].device, "source description");
        assert_eq!(uses[0].started_at, at(2));
    }

    #[test]
    fn a_camera_is_a_video_source_with_a_device_and_a_screen_is_one_without() {
        let mut model = capture_model();
        link(&mut model, LINK, CAMERA, VIDEO_STREAM, at(1));
        let uses = model.snapshot().uses;
        assert_eq!(kinds(&model), [(VIDEO_STREAM, UseKind::Camera)]);
        assert_eq!(uses[0].device, "v4l2_input.camera description");

        model.global_removed(LINK);
        link(&mut model, LINK + 1, PORTAL, VIDEO_STREAM, at(2));
        let uses = model.snapshot().uses;
        assert_eq!(kinds(&model), [(VIDEO_STREAM, UseKind::Screen)]);
        assert_eq!(uses[0].device, "", "a screen has no device");
    }

    #[test]
    fn a_screen_belongs_to_the_application_that_receives_it() {
        let mut model = capture_model();
        model.global_added(Global::Client {
            id: CLIENT,
            pid: Some(4000),
        });
        link(&mut model, LINK, PORTAL, VIDEO_STREAM, at(1));
        let used = &model.snapshot().uses[0];
        assert_eq!(used.app, "Meeting", "not xdpw-stream");
        assert_eq!(used.pid, None, "the receiver's client isn't the portal's");
    }

    #[test]
    fn the_receiver_s_client_gives_the_process() {
        let mut model = capture_model();
        model.global_added(Global::Node {
            id: VIDEO_STREAM,
            node: NodeGlobal {
                client: Some(CLIENT),
                ..stream_global(Class::VideoCapture, "Meeting")
            },
        });
        link(&mut model, LINK, CAMERA, VIDEO_STREAM, at(1));
        assert_eq!(model.snapshot().uses[0].pid, None, "no client global yet");
        model.global_added(Global::Client {
            id: CLIENT,
            pid: Some(4000),
        });
        assert_eq!(model.snapshot().uses[0].pid, Some(4000));
        model.global_added(Global::Client {
            id: CLIENT,
            pid: None,
        });
        assert_eq!(
            model.snapshot().uses[0].pid,
            Some(4000),
            "an unreadable update keeps it"
        );
        model.global_removed(CLIENT);
        assert_eq!(model.snapshot().uses[0].pid, None);
    }

    #[test]
    fn a_qualified_capture_class_counts() {
        let class = |class| NodeGlobal::read(props(&[("media.class", class)])).class;
        assert_eq!(class("Stream/Input/Audio/Internal"), Class::Capture);
        assert_eq!(class("Stream/Input/Video/Internal"), Class::VideoCapture);
        assert_eq!(class("Stream/Input/AudioX"), Class::Other);
    }

    /// A node as the registry's globals describe it: no `application.name` unless `app` is given.
    fn relay_node(
        model: &mut Model,
        id: u32,
        class: Class,
        description: &str,
        client: u32,
        device: Option<u32>,
        app: Option<&str>,
    ) {
        model.global_added(Global::Node {
            id,
            node: NodeGlobal {
                description: Some(description.to_owned()),
                class,
                device,
                client: Some(client),
                app: app.map(str::to_owned),
                ..NodeGlobal::default()
            },
        });
    }

    fn used_by(model: &Model) -> Vec<(String, String)> {
        model
            .snapshot()
            .uses
            .into_iter()
            .map(|used| (used.app, used.device))
            .collect()
    }

    const RAW_SOURCE: u32 = 108;
    const RELAY: u32 = 103;
    const PUBLIC_SOURCE: u32 = 114;
    const TEAMS: u32 = 98;

    /// The maintainer's laptop during a call (the registry's globals of a HFP headset): a raw
    /// source of the device, the loopback's capture side and its public source, one client's
    /// nodes, and Teams recording the public source.
    fn headset_model() -> Model {
        let mut model = ready_model();
        let (loopback_client, public) = (102, Some(138));
        relay_node(
            &mut model,
            RAW_SOURCE,
            Class::Source,
            "Jabra raw",
            45,
            public,
            None,
        );
        let capture = "Bluetooth internal capture stream for Jabra Evolve 65";
        relay_node(
            &mut model,
            RELAY,
            Class::Capture,
            capture,
            loopback_client,
            None,
            None,
        );
        let source = "Jabra Evolve 65";
        relay_node(
            &mut model,
            PUBLIC_SOURCE,
            Class::Source,
            source,
            loopback_client,
            public,
            None,
        );
        let teams = Some("Teams for Linux");
        relay_node(&mut model, TEAMS, Class::Capture, "Teams", 111, None, teams);
        link(&mut model, LINK, RAW_SOURCE, RELAY, at(1));
        model
    }

    #[test]
    fn a_loopbacks_capture_side_is_no_second_use_while_an_application_records_its_source() {
        let mut model = headset_model();
        assert_eq!(
            used_by(&model),
            [(
                "Bluetooth internal capture stream for Jabra Evolve 65".to_owned(),
                "Jabra raw".to_owned()
            )],
            "nobody records the public source yet: the open microphone is listed"
        );
        link(&mut model, LINK + 1, PUBLIC_SOURCE, TEAMS, at(2));
        assert_eq!(
            used_by(&model),
            [("Teams for Linux".to_owned(), "Jabra Evolve 65".to_owned())]
        );
        model.global_removed(LINK + 1);
        assert_eq!(used_by(&model).len(), 1, "the relay is listed again");
    }

    #[test]
    fn two_relays_in_a_chain_leave_the_application_at_its_end() {
        const ECHO_CANCEL_SOURCE: u32 = 120;
        const ECHO_CANCEL_CAPTURE: u32 = 121;
        let mut model = headset_model();
        // an echo canceller (client 130) records the public source into a source of its own
        relay_node(
            &mut model,
            ECHO_CANCEL_CAPTURE,
            Class::Capture,
            "ec capture",
            130,
            None,
            None,
        );
        relay_node(
            &mut model,
            ECHO_CANCEL_SOURCE,
            Class::Source,
            "Echo cancelled",
            130,
            None,
            None,
        );
        link(
            &mut model,
            LINK + 1,
            PUBLIC_SOURCE,
            ECHO_CANCEL_CAPTURE,
            at(2),
        );
        link(&mut model, LINK + 2, ECHO_CANCEL_SOURCE, TEAMS, at(3));
        assert_eq!(
            used_by(&model),
            [("Teams for Linux".to_owned(), "Echo cancelled".to_owned())]
        );
    }

    #[test]
    fn a_relay_of_another_device_of_the_same_client_stays_listed() {
        const OTHER_RAW: u32 = 140;
        const OTHER_RELAY: u32 = 141;
        const OTHER_PUBLIC: u32 = 142;
        let mut model = headset_model();
        link(&mut model, LINK + 1, PUBLIC_SOURCE, TEAMS, at(2));
        // a second headset's loopback in the same client, recorded by nobody
        relay_node(
            &mut model,
            OTHER_RAW,
            Class::Source,
            "Other raw",
            45,
            Some(150),
            None,
        );
        relay_node(
            &mut model,
            OTHER_RELAY,
            Class::Capture,
            "other capture",
            102,
            None,
            None,
        );
        relay_node(
            &mut model,
            OTHER_PUBLIC,
            Class::Source,
            "Other headset",
            102,
            Some(150),
            None,
        );
        link(&mut model, LINK + 2, OTHER_RAW, OTHER_RELAY, at(3));
        let apps: Vec<String> = used_by(&model).into_iter().map(|(app, _)| app).collect();
        assert_eq!(apps, ["Teams for Linux", "other capture"]);
    }

    #[test]
    fn a_capture_stream_with_no_source_of_its_own_stays_listed() {
        let mut model = headset_model();
        // a client that is not the relay's records the public source and makes no source itself
        link(&mut model, LINK + 1, PUBLIC_SOURCE, TEAMS, at(2));
        relay_node(&mut model, 160, Class::Capture, "hidden?", 170, None, None);
        link(&mut model, LINK + 2, RAW_SOURCE, 160, at(3));
        let apps: Vec<String> = used_by(&model).into_iter().map(|(app, _)| app).collect();
        assert_eq!(apps, ["Teams for Linux", "hidden?"]);
    }

    #[test]
    fn a_qualified_capture_class_that_feeds_nothing_is_listed() {
        let mut model = ready_model();
        let class =
            NodeGlobal::read(|key| (key == "media.class").then_some("Stream/Input/Audio/Internal"));
        assert_eq!(class.class, Class::Capture);
        model.global_added(Global::Node {
            id: RECORDER,
            node: NodeGlobal {
                client: Some(CLIENT),
                description: Some("disguised".into()),
                ..class
            },
        });
        link(&mut model, LINK, SOURCE, RECORDER, at(1));
        assert_eq!(used_by(&model).len(), 1);
    }

    #[test]
    fn removing_the_link_or_the_stream_removes_the_use() {
        let mut model = capture_model();
        link(&mut model, LINK, SOURCE, RECORDER, at(1));
        link(&mut model, LINK + 1, CAMERA, VIDEO_STREAM, at(1));
        assert_eq!(kinds(&model).len(), 2);
        model.global_removed(LINK);
        assert_eq!(kinds(&model), [(VIDEO_STREAM, UseKind::Camera)]);
        model.global_removed(VIDEO_STREAM);
        assert_eq!(kinds(&model), []);
    }

    #[test]
    fn two_streams_on_one_source_are_two_uses_oldest_first_with_the_stream_s_own_since() {
        let mut model = capture_model();
        model.global_added(Global::Node {
            id: RECORDER + 10,
            node: stream_global(Class::Capture, "Recorder"),
        });
        // the higher id was linked first, and a second link of a stream doesn't change its time
        link(&mut model, LINK, SOURCE, RECORDER + 10, at(5));
        link(&mut model, LINK + 1, SOURCE, RECORDER, at(9));
        link(&mut model, LINK + 2, SOURCE, RECORDER, at(7));
        let uses = model.snapshot().uses;
        let order: Vec<_> = uses
            .iter()
            .map(|used| (used.id.0, used.started_at))
            .collect();
        assert_eq!(order, [(RECORDER + 10, at(5)), (RECORDER, at(7))]);
        assert_eq!(uses[0].app, "Recorder");
    }

    #[test]
    fn the_app_id_is_the_lower_case_name_until_the_identity_says_better() {
        let mut model = capture_model();
        link(&mut model, LINK, SOURCE, RECORDER, at(1));
        assert_eq!(model.snapshot().uses[0].app_id, "meeting");
    }

    #[test]
    fn a_use_present_at_the_start_has_the_time_of_the_first_global() {
        let mut model = capture_model();
        let before = SystemTime::now();
        model.global_added(Global::Link {
            id: LINK,
            output: SOURCE,
            input: RECORDER,
        });
        let started_at = model.snapshot().uses[0].started_at;
        assert!(before <= started_at && started_at <= SystemTime::now());
    }

    #[test]
    fn choosing_a_default_writes_the_configured_one() {
        let mut model = mixer_model();
        model.commands.push_back(Command::SetDefault {
            direction: Direction::Output,
            name: "hdmi".to_owned(),
        });
        model.commands.push_back(Command::SetDefault {
            direction: Direction::Input,
            name: "no such node".to_owned(),
        });
        assert_eq!(
            model.plan_writes(),
            [Write::Metadata {
                metadata: METADATA,
                key: CONFIGURED_SINK,
                value: r#"{"name":"hdmi"}"#.to_owned(),
            }]
        );
    }

    #[test]
    fn nodes_and_their_devices_are_bound_on_demand() {
        let mut model = ready_model();
        let mut seq = 10;
        model.global_added(Global::Device { id: CARD });
        model.global_added(Global::Node {
            id: OTHER_SINK,
            node: node_global("card sink", Some(CARD)),
        });
        assert_eq!(turn(&mut model, &mut seq), Bindings::default());
        set_default(&mut model, DEFAULT_SINK, "card sink");
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.bind.nodes, [OTHER_SINK]);
        assert_eq!(bindings.bind.devices, [CARD]);
        assert_eq!(bindings.unbind.nodes, [SINK]);
    }

    #[test]
    fn an_error_on_a_node_leaves_the_run_going() {
        let mut model = ready_model();
        model.core_error(SINK, -14, "Bad address");
        model.core_error(SINK, -2, "no such node");
        assert!(model.take_fatal().is_none());
        assert!(
            model
                .snapshot()
                .devices
                .iter()
                .any(|device| device.id == DeviceId::Node(NodeId(SINK)))
        );
    }

    #[test]
    fn an_error_on_the_connection_ends_the_run() {
        let mut model = Model::default();
        model.core_error(CORE, -32, "connection error");
        assert_matches!(model.take_fatal(), Some(Error::Disconnected));
        model.core_error(CORE, -22, "invalid argument");
        assert_matches!(
            model.take_fatal(),
            Some(Error::Pipewire { object: CORE, .. })
        );
        model.core_error(super::CLIENT, -14, "Bad address");
        assert_matches!(
            model.take_fatal(),
            Some(Error::Pipewire {
                object: super::CLIENT,
                ..
            })
        );
    }

    #[test]
    fn a_bound_node_has_a_kind_a_bus_and_an_icon_from_its_properties() {
        let read = |pairs: &[(&str, &str)]| NodeInfo::read(props(pairs));
        let headset = read(&[
            ("device.form-factor", "headset"),
            ("device.bus", "bluetooth"),
            ("device.icon-name", "audio-headset-bluetooth"),
        ]);
        assert_eq!(headset.kind(Direction::Output), DeviceKind::Headset);
        assert_eq!(headset.bus, DeviceBus::Bluetooth);
        assert_eq!(
            headset.icon_name.as_deref(),
            Some("audio-headset-bluetooth")
        );

        let internal = read(&[("device.form-factor", "internal"), ("device.bus", "pci")]);
        assert_eq!(internal.kind(Direction::Input), DeviceKind::Microphone);
        assert_eq!(internal.kind(Direction::Output), DeviceKind::Speaker);
        assert_eq!(internal.bus, DeviceBus::Pci);
        assert_eq!(internal.icon_name, None);

        let bare = read(&[]);
        assert_eq!(
            (bare.kind(Direction::Output), bare.bus, bare.icon_name),
            (DeviceKind::Other, DeviceBus::Other, None)
        );
    }

    #[test]
    fn a_device_has_its_state_once_its_info_and_its_volume_are_read() {
        let mut model = Model::default();
        model.global_added(Global::Node {
            id: SINK,
            node: node_global("sink", None),
        });
        model.bound_nodes.insert(SINK, BoundNode::default());
        let find = |model: &Model| {
            model
                .snapshot()
                .devices
                .into_iter()
                .find(|device| device.name == "sink")
                .expect("the sink is listed")
        };
        model.node_props(SINK, &volume_props(0.5, false));
        assert!(
            !find(&model).has_state,
            "the volume alone leaves the profile and the plug unknown"
        );
        model.node_info(
            SINK,
            NodeInfo::read(props(&[("device.profile.description", "Speaker")])),
        );
        let read = find(&model);
        assert!(read.has_state && read.profile == "Speaker");
    }

    #[test]
    fn a_device_shows_what_its_bound_node_says_and_nothing_before() {
        let mut model = Model::default();
        model.global_added(Global::Node {
            id: SINK,
            node: node_global("bluez_output.AA", None),
        });
        let find = |model: &Model| {
            model
                .snapshot()
                .devices
                .into_iter()
                .find(|device| device.name == "bluez_output.AA")
                .expect("the sink is listed")
        };
        let unbound = find(&model);
        assert_eq!(
            (unbound.kind, unbound.bus, unbound.icon_name.as_str()),
            (DeviceKind::Other, DeviceBus::Other, "")
        );
        model.bound_nodes.insert(SINK, BoundNode::default());
        model.node_info(
            SINK,
            NodeInfo::read(props(&[
                ("device.form-factor", "headphone"),
                ("device.bus", "bluetooth"),
                ("device.icon-name", "audio-headphones-bluetooth"),
            ])),
        );
        let bound = find(&model);
        assert_eq!(
            (bound.kind, bound.bus, bound.icon_name.as_str()),
            (
                DeviceKind::Headphones,
                DeviceBus::Bluetooth,
                "audio-headphones-bluetooth"
            )
        );
    }

    #[test]
    fn a_bluetooth_sink_carries_its_address_once_read() {
        let mut model = Model::default();
        for (id, name) in [(SINK, "bluez_output.AA"), (SINK + 1, "alsa_output.pci")] {
            model.global_added(Global::Node {
                id,
                node: node_global(name, None),
            });
            model.bound_nodes.insert(id, BoundNode::default());
        }
        let address = |model: &Model, name: &str| {
            model
                .snapshot()
                .devices
                .into_iter()
                .find(|device| device.name == name)
                .and_then(|device| device.bluetooth_address)
        };
        assert_eq!(address(&model, "bluez_output.AA"), None, "before its info");
        model.node_info(
            SINK,
            NodeInfo::read(props(&[("api.bluez5.address", "aa:bb:cc:dd:ee:ff")])),
        );
        model.node_info(SINK + 1, NodeInfo::read(props(&[("device.bus", "pci")])));
        assert_eq!(
            address(&model, "bluez_output.AA").as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );
        assert_eq!(address(&model, "alsa_output.pci"), None);
    }

    #[test]
    fn a_node_is_known_by_its_media_class() {
        let class = |class| NodeGlobal::read(props(&[("media.class", class)])).class;
        assert_eq!(class("Audio/Sink"), Class::Sink);
        assert_eq!(class("Audio/Sink/Virtual"), Class::Sink);
        assert_eq!(class("Audio/SinkX"), Class::Other);
        assert_eq!(class("Audio/Source"), Class::Source);
        assert_eq!(class("Audio/Source/Virtual"), Class::Source);
        assert_eq!(class("Audio/Duplex"), Class::Other);
        assert_eq!(class("Stream/Output/Audio"), Class::Playback);
        assert_eq!(class("Stream/Input/Audio"), Class::Capture);
        assert_eq!(class("Video/Source"), Class::Video);
        assert_eq!(NodeGlobal::read(props(&[])).class, Class::Other);
    }

    /// The ready model with the sink named as the default source too, as WirePlumber allows.
    fn monitor_model() -> Model {
        let mut model = ready_model();
        let mut seq = 10;
        set_default(&mut model, DEFAULT_SOURCE, "sink");
        let bindings = turn(&mut model, &mut seq);
        assert_eq!(bindings.unbind.nodes, [SOURCE]);
        model.sync_done(seq);
        assert!(model.settled());
        model
    }

    #[test]
    fn a_sink_named_as_the_source_is_its_monitor() {
        let state = monitor_model().snapshot();
        let sink = state.default_output().unwrap();
        let source = state.default_input().unwrap();
        assert_eq!(sink.id, DeviceId::Node(NodeId(SINK)));
        assert!((sink.volume - 0.5).abs() < 1e-5);
        assert!(!sink.muted);
        assert_eq!(source.id, DeviceId::Monitor(NodeId(SINK)));
        assert_eq!(source.name, "sink.monitor");
        assert_eq!(source.direction, Direction::Input);
        assert_eq!(
            state.devices.iter().filter(|device| device.default).count(),
            2
        );
        assert!((source.volume - 0.3).abs() < 1e-5);
        assert!(source.muted);
    }

    #[test]
    fn a_monitor_is_written_to_its_own_props_and_the_sink_to_its_own() {
        let mut model = monitor_model();
        let mut command = |command| {
            model.request(Request::Command(command));
            model.plan_writes()
        };
        let monitor = DeviceId::Monitor(NodeId(SINK));
        assert_eq!(
            command(Command::SetMuted {
                node: monitor,
                muted: false
            }),
            [Write::Node {
                node: SINK,
                change: Change::MonitorMute(false)
            }]
        );
        let writes = command(Command::SetVolume {
            node: monitor,
            volume: 0.6,
        });
        let [
            Write::Node {
                node: SINK,
                change: Change::MonitorVolumes(volumes),
            },
        ] = writes.as_slice()
        else {
            panic!("{writes:?}")
        };
        assert!((volumes[0] - 0.6).abs() < 1e-5);
        assert_eq!(
            command(Command::SetMuted {
                node: DeviceId::Node(NodeId(SINK)),
                muted: true
            }),
            [Write::Node {
                node: SINK,
                change: Change::Mute(true)
            }]
        );
    }

    #[test]
    fn a_monitor_command_for_a_node_that_isnt_the_source_is_ignored() {
        let mut model = ready_model();
        for monitor in [SINK, SOURCE] {
            model.request(Request::Command(Command::SetMuted {
                node: DeviceId::Monitor(NodeId(monitor)),
                muted: false,
            }));
        }
        assert_eq!(model.plan_writes(), []);
    }

    #[test]
    fn a_node_volume_is_written_to_its_props_keeping_the_balance() {
        let mut model = ready_model();
        model.node_props(
            SINK,
            &pod::Props {
                volumes: Some(vec![to_linear(0.2), to_linear(0.6)]),
                ..pod::Props::default()
            },
        );
        model.request(Request::Command(Command::SetVolume {
            node: DeviceId::Node(NodeId(SINK)),
            volume: 0.8,
        }));
        let writes = model.plan_writes();
        let [
            Write::Node {
                node: SINK,
                change: Change::Volumes(volumes),
            },
        ] = writes.as_slice()
        else {
            panic!("{writes:?}")
        };
        assert!((volumes[0] - 0.4).abs() < 1e-5);
        assert!((volumes[1] - 1.2).abs() < 1e-5);
    }

    #[test]
    fn writes_that_change_nothing_are_not_sent() {
        let mut model = ready_model();
        for command in [
            Command::SetVolume {
                node: DeviceId::Node(NodeId(SINK)),
                volume: 0.5,
            },
            Command::SetMuted {
                node: DeviceId::Node(NodeId(SINK)),
                muted: false,
            },
            // not a default: not bound
            Command::SetMuted {
                node: DeviceId::Node(NodeId(OTHER_SINK)),
                muted: true,
            },
            Command::SetVolume {
                node: DeviceId::Node(NodeId(SINK)),
                volume: f32::NAN,
            },
        ] {
            model.request(Request::Command(command));
        }
        assert_eq!(model.plan_writes(), []);
        model.request(Request::Command(Command::SetMuted {
            node: DeviceId::Node(NodeId(SINK)),
            muted: true,
        }));
        assert_eq!(
            model.plan_writes(),
            [Write::Node {
                node: SINK,
                change: Change::Mute(true)
            }]
        );
    }

    /// A model whose default sink is a card's node with a route for card profile device 1.
    fn card_model(step: Option<f32>) -> Model {
        card_model_at(0.5, step)
    }

    fn card_model_at(volume: f32, step: Option<f32>) -> Model {
        let mut model = ready_model();
        let mut seq = 10;
        model.global_added(Global::Device { id: CARD });
        model.global_added(Global::Node {
            id: OTHER_SINK,
            node: node_global("card sink", Some(CARD)),
        });
        set_default(&mut model, DEFAULT_SINK, "card sink");
        turn(&mut model, &mut seq);
        model.node_info(OTHER_SINK, device_info(Some(1), false));
        model.node_props(OTHER_SINK, &volume_props(volume, false));
        model.device_route(CARD, 0, card_route(volume, step));
        model.sync_done(seq);
        assert!(model.settled());
        model
    }

    fn card_route(volume: f32, step: Option<f32>) -> pod::Route {
        pod::Route {
            index: 7,
            device: 1,
            props: Some(pod::Props {
                step,
                ..volume_props(volume, false)
            }),
            unavailable: false,
        }
    }

    fn port_choice(index: i32, name: &str, devices: &[i32], unavailable: bool) -> pod::RouteChoice {
        pod::RouteChoice {
            index: Some(index),
            name: Some(name.to_owned()),
            description: Some(name.to_uppercase()),
            devices: devices.to_vec(),
            unavailable,
        }
    }

    /// The card's routes: speaker (7, active), headphones (8, unplugged), and an HDMI one for
    /// another card profile device.
    fn with_ports(model: &mut Model) {
        plug_headphones(model, false);
    }

    fn plug_headphones(model: &mut Model, plugged: bool) {
        for (index, choice) in [
            port_choice(7, "speaker", &[1], false),
            port_choice(8, "headphones", &[1, 2], !plugged),
            port_choice(9, "hdmi", &[3], false),
        ]
        .into_iter()
        .enumerate()
        {
            model.device_route_choice(CARD, u32::try_from(index).unwrap_or(0), choice);
        }
    }

    fn card_ports(model: &Model) -> Vec<(String, String, bool, bool)> {
        let state = model.snapshot();
        let sink = state
            .devices
            .iter()
            .find(|device| device.name == "card sink");
        sink.map(|sink| {
            sink.ports
                .iter()
                .map(|port| {
                    (
                        port.id.clone(),
                        port.description.clone(),
                        port.unplugged,
                        port.active,
                    )
                })
                .collect()
        })
        .unwrap_or_default()
    }

    #[test]
    fn a_device_lists_the_ports_of_its_card_profile_device() {
        let mut model = card_model(None);
        assert_eq!(card_ports(&model), []);
        with_ports(&mut model);
        assert_eq!(
            card_ports(&model),
            [
                ("speaker".to_owned(), "SPEAKER".to_owned(), false, true),
                (
                    "headphones".to_owned(),
                    "HEADPHONES".to_owned(),
                    true,
                    false
                ),
            ]
        );
    }

    #[test]
    fn a_device_not_known_has_no_ports() {
        let mut model = card_model(None);
        with_ports(&mut model);
        let sink = model
            .snapshot()
            .devices
            .into_iter()
            .find(|d| d.name == "sink");
        assert_eq!(sink.map(|sink| sink.ports), Some(Vec::new()));
    }

    fn set_port(model: &mut Model, port: &str) -> Vec<Write> {
        model.request(Request::Command(Command::SetPort {
            node: NodeId(OTHER_SINK),
            port: port.to_owned(),
        }));
        model.plan_writes()
    }

    #[test]
    fn a_port_is_written_by_index_and_device() {
        let mut model = card_model(None);
        let mut seq = 20;
        with_ports(&mut model);
        // the active port, an unplugged one, one of another profile device, and a stranger
        assert_eq!(set_port(&mut model, "speaker"), []);
        assert_eq!(set_port(&mut model, "headphones"), []);
        assert_eq!(set_port(&mut model, "hdmi"), []);
        assert_eq!(set_port(&mut model, "nope"), []);

        plug_headphones(&mut model, true);
        assert_eq!(
            set_port(&mut model, "headphones"),
            [Write::Port {
                device: CARD,
                index: 8,
                route_device: 1
            }]
        );
        // the device is read again before a write follows
        set_card_volume(&mut model, 0.9);
        assert_eq!(model.plan_writes(), []);
        sync(&mut model, &mut seq);
    }

    fn set_card_volume(model: &mut Model, volume: f32) {
        model.request(Request::Command(Command::SetVolume {
            node: DeviceId::Node(NodeId(OTHER_SINK)),
            volume,
        }));
    }

    fn route_volume(writes: &[Write]) -> Option<f32> {
        match writes {
            [
                Write::Route {
                    device: CARD,
                    index: 7,
                    route_device: 1,
                    change: Change::Volumes(volumes),
                },
            ] => volumes.first().copied(),
            _ => None,
        }
    }

    #[test]
    fn route_writes_wait_for_the_device_and_the_latest_queued_volume_follows() {
        let mut model = card_model(None);
        let mut seq = 20;
        set_card_volume(&mut model, 0.6);
        assert_eq!(route_volume(&model.plan_writes()), Some(0.6));

        set_card_volume(&mut model, 0.7);
        set_card_volume(&mut model, 0.8);
        assert_eq!(model.plan_writes(), [], "waiting for the device");

        device_answers(&mut model, &mut seq, CARD, SERIAL, |model| {
            model.device_route(CARD, 0, card_route(0.6, None));
        });
        assert_eq!(route_volume(&model.plan_writes()), Some(0.8));
        assert_eq!(model.plan_writes(), [], "waiting again");
    }

    #[test]
    fn a_volume_command_replaces_the_volume_queued_before_it() {
        let mut model = card_model(None);
        let mut seq = 20;
        set_card_volume(&mut model, 0.6);
        assert_eq!(route_volume(&model.plan_writes()), Some(0.6));
        set_card_volume(&mut model, 0.7);
        assert_eq!(model.plan_writes(), [], "waiting for the device");

        // the device answers, and the next volume arrives in the same turn
        device_answers(&mut model, &mut seq, CARD, SERIAL, |model| {
            model.device_route(CARD, 0, card_route(0.6, None));
        });
        set_card_volume(&mut model, 0.9);
        assert_eq!(route_volume(&model.plan_writes()), Some(0.9));
        device_answers(&mut model, &mut seq, CARD, 0, |model| {
            model.device_route(CARD, 0, card_route(0.9, None));
        });
        assert_eq!(model.plan_writes(), [], "0.7 is older than 0.9");
    }

    #[test]
    fn a_mute_command_replaces_the_mute_queued_before_it() {
        let mut model = card_model(None);
        let mut seq = 20;
        let mute = |model: &mut Model, muted| {
            model.request(Request::Command(Command::SetMuted {
                node: DeviceId::Node(NodeId(OTHER_SINK)),
                muted,
            }));
        };
        set_card_volume(&mut model, 0.6);
        assert_eq!(route_volume(&model.plan_writes()), Some(0.6));
        mute(&mut model, true);
        assert_eq!(model.plan_writes(), [], "waiting for the device");

        device_answers(&mut model, &mut seq, CARD, SERIAL, |model| {
            model.device_route(CARD, 0, card_route(0.6, None));
        });
        mute(&mut model, false);
        assert_eq!(model.plan_writes(), [], "unmuted already, and newer");
    }

    fn planned_route_volume(step: f32, current: f32, request: f32) -> Option<f32> {
        let mut model = card_model_at(current, Some(step));
        set_card_volume(&mut model, request);
        route_volume(&model.plan_writes())
    }

    fn assert_writes(written: Option<f32>, expected: f32) {
        assert!(
            written.is_some_and(|written| (written - expected).abs() < 1e-4),
            "{written:?} is not {expected}"
        );
    }

    #[test]
    fn a_route_write_below_the_volume_step_moves_one_step() {
        assert_writes(planned_route_volume(0.0625, 0.5, 0.51), 0.5625);
        assert_writes(planned_route_volume(0.0625, 0.5, 0.49), 0.4375);
    }

    #[test]
    fn a_route_write_of_the_current_volume_writes_nothing() {
        assert_eq!(planned_route_volume(0.0625, 0.5, 0.5), None);
    }

    #[test]
    fn a_route_write_below_the_step_near_silence_goes_to_silence() {
        assert_writes(planned_route_volume(0.0625, 0.03, 0.02), 0.0);
        assert_writes(planned_route_volume(0.0625, 0.03, 0.0), 0.0);
    }

    #[test]
    fn a_route_write_one_step_up_is_clamped_at_the_top() {
        assert_writes(planned_route_volume(0.0625, 1.4, 1.41), 1.4625);
        // clamped to the maximum the move is below the step, which the device can't represent
        assert_eq!(planned_route_volume(0.0625, 1.46, 1.47), None);
    }

    #[test]
    fn a_route_write_bigger_than_the_step_is_written_as_asked() {
        assert_writes(planned_route_volume(0.0625, 0.5, 0.6), 0.6);
    }

    #[test]
    fn a_node_without_a_route_writes_a_small_change_as_asked() {
        let mut model = ready_model();
        model.node_props(SINK, &volume_props(0.5, false));
        model.request(Request::Command(Command::SetVolume {
            node: DeviceId::Node(NodeId(SINK)),
            volume: 0.51,
        }));
        assert_matches!(
            model.plan_writes().as_slice(),
            [Write::Node {
                change: Change::Volumes(_),
                ..
            }]
        );
    }

    #[test]
    fn empty_volume_lists_record_nothing() {
        let mut model = ready_model();
        model.node_props(SINK, &volume_props(0.5, false));
        let recorded = |model: &Model| {
            model
                .bound_nodes
                .get(&SINK)
                .map(|node| (node.channels.clone(), node.monitor.clone()))
        };
        let before = recorded(&model);
        model.node_props(
            SINK,
            &pod::Props {
                volumes: Some(vec![]),
                monitor_volumes: Some(vec![]),
                ..pod::Props::default()
            },
        );
        assert_eq!(recorded(&model), before);
    }

    #[test]
    fn a_route_mute_waits_for_the_device_too() {
        let mut model = card_model(None);
        let mut seq = 20;
        set_card_volume(&mut model, 0.6);
        model.request(Request::Command(Command::SetMuted {
            node: DeviceId::Node(NodeId(OTHER_SINK)),
            muted: true,
        }));
        assert_eq!(route_volume(&model.plan_writes()), Some(0.6));
        device_answers(&mut model, &mut seq, CARD, SERIAL, |model| {
            model.device_route(CARD, 0, card_route(0.6, None));
        });
        assert_eq!(
            model.plan_writes(),
            [Write::Route {
                device: CARD,
                index: 7,
                route_device: 1,
                change: Change::Mute(true)
            }]
        );
    }

    /// A Bluetooth headset's sink and source as a live PipeWire with WirePlumber reported them
    /// (`pw-dump`): both on card 88, the sink through route 1 with Bluetooth's 128 volume steps.
    mod bluez {
        use super::*;

        pub(super) const CARD: u32 = 88;
        pub(super) const SINK: u32 = 89;
        pub(super) const SOURCE: u32 = 135;
        const SINK_NAME: &str = "bluez_output.C4_A9_B8_16_BA_72.1";
        const SOURCE_NAME: &str = "bluez_input.C4:A9:B8:16:BA:72";
        pub(super) const STEP: f32 = 0.007_812;
        /// The volume both channels had, 0.66 cubed.
        pub(super) const LINEAR: f32 = 0.287_496;

        pub(super) fn sink_props(volume: f32, mute: bool) -> pod::Props {
            pod::Props {
                volumes: Some(vec![to_linear(volume); 2]),
                positions: Some(vec![
                    pipewire::spa::sys::SPA_AUDIO_CHANNEL_FL,
                    pipewire::spa::sys::SPA_AUDIO_CHANNEL_FR,
                ]),
                mute: Some(mute),
                ..pod::Props::default()
            }
        }

        /// The card's routes in the order PipeWire enumerates them: the input (card profile
        /// device 0), then the output (1).
        pub(super) fn routes(volume: f32, mute: bool) -> [pod::Route; 2] {
            [
                pod::Route {
                    index: 0,
                    device: 0,
                    props: Some(pod::Props {
                        volumes: Some(vec![1.0]),
                        positions: Some(vec![pipewire::spa::sys::SPA_AUDIO_CHANNEL_MONO]),
                        mute: Some(false),
                        ..pod::Props::default()
                    }),
                    unavailable: false,
                },
                pod::Route {
                    index: 1,
                    device: 1,
                    props: Some(pod::Props {
                        step: Some(STEP),
                        ..sink_props(volume, mute)
                    }),
                    unavailable: false,
                },
            ]
        }

        pub(super) fn read_routes(model: &mut Model, volume: f32, mute: bool) {
            for (index, route) in (0..).zip(routes(volume, mute)) {
                model.device_route(CARD, index, route);
            }
        }

        /// The model once the service is ready on that PipeWire.
        pub(super) fn model() -> Model {
            let mut model = Model::default();
            let mut seq = 0;
            turn(&mut model, &mut seq);
            model.global_added(Global::Metadata {
                id: METADATA,
                name: Some("default".to_owned()),
            });
            model.global_added(Global::Device { id: CARD });
            for (id, name, class) in [
                (SINK, SINK_NAME, "Audio/Sink"),
                (SOURCE, SOURCE_NAME, "Audio/Source"),
            ] {
                model.global_added(Global::Node {
                    id,
                    node: NodeGlobal::read(props(&[
                        ("node.name", name),
                        ("media.class", class),
                        ("node.description", "soundcore AeroFit 2"),
                        ("device.id", "88"),
                    ])),
                });
            }
            model.sync_done(seq);
            turn(&mut model, &mut seq);
            set_default(&mut model, DEFAULT_SINK, SINK_NAME);
            set_default(&mut model, DEFAULT_SOURCE, SOURCE_NAME);
            model.sync_done(seq);
            let bindings = turn(&mut model, &mut seq);
            assert_eq!(bindings.bind.devices, [CARD]);
            // a bound device's first info lists its params; its routes are read from there
            model.device_info(CARD, Some(listed(READ_WRITE)));
            assert_eq!(model.plan_enumerations(), [CARD]);
            sync(&mut model, &mut seq);
            for (id, route_device) in [(SINK, "1"), (SOURCE, "0")] {
                model.node_info(
                    id,
                    NodeInfo::read(props(&[
                        ("node.description", "soundcore AeroFit 2"),
                        ("device.id", "88"),
                        ("card.profile.device", route_device),
                    ])),
                );
            }
            model.node_props(SINK, &sink_props(0.66, false));
            model.node_props(
                SOURCE,
                &pod::Props {
                    volumes: Some(vec![1.0]),
                    ..pod::Props::default()
                },
            );
            read_routes(&mut model, 0.66, false);
            model.sync_done(seq);
            assert!(model.take_ready());
            let snapshot = model.snapshot();
            let sink = snapshot.default_output().unwrap();
            // the recorded 0.287496 on both channels is 0.66 on the cubic scale
            assert!((sink.volume - volume::from_linear(LINEAR)).abs() < 1e-5);
            assert!((sink.volume - 0.66).abs() < 1e-5);
            model
        }

        pub(super) fn command(model: &mut Model, command: Command) -> Vec<Write> {
            model.request(Request::Command(command));
            model.plan_writes()
        }

        pub(super) fn volume(volume: f32) -> Command {
            Command::SetVolume {
                node: DeviceId::Node(NodeId(SINK)),
                volume,
            }
        }

        pub(super) fn mute(muted: bool) -> Command {
            Command::SetMuted {
                node: DeviceId::Node(NodeId(SINK)),
                muted,
            }
        }

        pub(super) fn route_write(writes: &[Write]) -> Option<&Change> {
            match writes {
                [
                    Write::Route {
                        device: CARD,
                        index: 1,
                        route_device: 1,
                        change,
                    },
                ] => Some(change),
                _ => None,
            }
        }
    }

    fn volumes_close(change: Option<&Change>, volume: f32) -> bool {
        matches!(change, Some(Change::Volumes(volumes))
            if volumes.len() == 2 && volumes.iter().all(|v| (v - volume).abs() < 1e-5))
    }

    #[test]
    fn bluetooth_volume_steps_follow_each_other() {
        let mut model = bluez::model();
        let mut seq = 100;
        let writes = bluez::command(&mut model, bluez::volume(0.68));
        assert!(
            volumes_close(bluez::route_write(&writes), 0.68),
            "{writes:?}"
        );

        // pressed again before the card answered: waits for it
        assert_eq!(bluez::command(&mut model, bluez::volume(0.70)), []);
        model.node_props(bluez::SINK, &bluez::sink_props(0.68, false));
        device_answers(&mut model, &mut seq, bluez::CARD, SERIAL, |model| {
            bluez::read_routes(model, 0.68, false);
        });
        let writes = model.plan_writes();
        assert!(
            volumes_close(bluez::route_write(&writes), 0.70),
            "{writes:?}"
        );

        model.node_props(bluez::SINK, &bluez::sink_props(0.70, false));
        device_answers(&mut model, &mut seq, bluez::CARD, 0, |model| {
            bluez::read_routes(model, 0.70, false);
        });
        assert!((model.snapshot().default_output().unwrap().volume - 0.70).abs() < 1e-5);
        let writes = bluez::command(&mut model, bluez::volume(0.68));
        assert!(
            volumes_close(bluez::route_write(&writes), 0.68),
            "{writes:?}"
        );
    }

    #[test]
    fn bluetooth_unmute_follows_mute() {
        let mut model = bluez::model();
        let mut seq = 100;
        let writes = bluez::command(&mut model, bluez::mute(true));
        assert_eq!(bluez::route_write(&writes), Some(&Change::Mute(true)));

        model.node_props(bluez::SINK, &bluez::sink_props(0.66, true));
        device_answers(&mut model, &mut seq, bluez::CARD, SERIAL, |model| {
            bluez::read_routes(model, 0.66, true);
        });
        assert!(model.snapshot().default_output().unwrap().muted);
        let writes = bluez::command(&mut model, bluez::mute(false));
        assert_eq!(bluez::route_write(&writes), Some(&Change::Mute(false)));
    }

    #[test]
    fn a_route_write_the_card_ignores_waits_only_for_its_sync() {
        let mut model = bluez::model();
        let mut seq = 100;
        let writes = bluez::command(&mut model, bluez::volume(0.68));
        assert!(
            volumes_close(bluez::route_write(&writes), 0.68),
            "{writes:?}"
        );

        // no info: the card changed nothing, and the sync after the write says so
        let write = sync(&mut model, &mut seq);
        model.sync_done(write);
        assert_eq!(model.plan_enumerations(), Vec::<u32>::new());
        let writes = bluez::command(&mut model, bluez::volume(0.70));
        assert!(
            volumes_close(bluez::route_write(&writes), 0.70),
            "{writes:?}"
        );
    }

    #[test]
    fn a_route_change_from_elsewhere_is_read_before_the_next_write() {
        let mut model = bluez::model();
        let mut seq = 100;
        // another tool turns the headset down to 0.5 and mutes it
        model.device_info(bluez::CARD, Some(listed(READ_WRITE | SERIAL)));
        assert_eq!(model.plan_enumerations(), [bluez::CARD]);
        let read = sync(&mut model, &mut seq);
        bluez::read_routes(&mut model, 0.5, true);
        model.node_props(bluez::SINK, &bluez::sink_props(0.5, true));
        model.sync_done(read);

        // back to where the service last saw it: a write, not a skip against the old routes
        let writes = bluez::command(&mut model, bluez::volume(0.66));
        assert!(
            volumes_close(bluez::route_write(&writes), 0.66),
            "{writes:?}"
        );
        // an info that changes nothing in the routes reads nothing
        model.device_info(bluez::CARD, Some(listed(READ_WRITE | SERIAL)));
        assert_eq!(model.plan_enumerations(), Vec::<u32>::new());
    }

    #[test]
    fn routes_read_again_as_none_leave_the_node_to_write_to() {
        let mut model = bluez::model();
        let mut seq = 100;
        // the headset switches to a profile without an active route
        model.device_info(bluez::CARD, Some(listed(READ_WRITE | SERIAL)));
        assert_eq!(model.plan_enumerations(), [bluez::CARD]);
        let read = sync(&mut model, &mut seq);
        model.sync_done(read);

        let writes = bluez::command(&mut model, bluez::volume(0.4));
        assert_matches!(writes.as_slice(), [Write::Node { .. }]);
    }

    #[test]
    fn a_device_read_again_holds_back_the_writes_planned_in_the_same_turn() {
        let mut model = bluez::model();
        model.device_info(bluez::CARD, Some(listed(READ_WRITE | SERIAL)));
        model.request(Request::Command(bluez::mute(true)));
        let plan = model.plan();
        assert_eq!(plan.enumerations, [bluez::CARD]);
        assert_eq!(
            plan.writes,
            [],
            "a mute compared against routes that are being read would be dropped or misplaced"
        );
        assert!(plan.sync, "the read ends with a sync");
    }

    #[test]
    fn a_change_of_the_enumerated_routes_alone_reads_the_routes_again() {
        let mut model = bluez::model();
        let listed = |param, enumerated| Some(ParamFlags { param, enumerated });
        // the first info after the one that bound the device lists the enumeration
        model.device_info(bluez::CARD, listed(READ_WRITE, READ_WRITE));
        assert_eq!(model.plan_enumerations(), [bluez::CARD]);
        model.device_info(bluez::CARD, listed(READ_WRITE, READ_WRITE));
        assert_eq!(
            model.plan_enumerations(),
            Vec::<u32>::new(),
            "nothing changed"
        );
        // a port nothing is routed through became available: only the enumeration's serial flips
        model.device_info(bluez::CARD, listed(READ_WRITE, READ_WRITE | SERIAL));
        assert_eq!(model.plan_enumerations(), [bluez::CARD]);
        // the enumeration says what changed; whether the routes can be read is the param's own
        model.device_info(bluez::CARD, listed(SERIAL, READ_WRITE));
        assert_eq!(model.plan_enumerations(), Vec::<u32>::new());
    }

    #[test]
    fn a_volume_for_a_device_not_read_yet_waits_for_it() {
        let mut model = card_model(None);
        let mut seq = 20;
        model.global_removed(CARD);
        model.global_added(Global::Device { id: CARD });
        turn(&mut model, &mut seq);
        set_card_volume(&mut model, 0.6);
        assert_eq!(model.plan_writes(), []);
        model.device_route(CARD, 0, card_route(0.5, None));
        model.sync_done(seq);
        assert_eq!(route_volume(&model.plan_writes()), Some(0.6));
    }

    mod cards {
        use super::*;

        const HEADSET: u32 = 88;
        const BUILTIN: u32 = 60;
        const HEADSET_NAME: &str = "bluez_card.AA_BB_CC_DD_EE_FF";
        const A2DP: i32 = 1;
        const HFP: i32 = 2;

        fn card(name: &str, description: &str, bluetooth: bool) -> CardGlobal {
            let mut pairs = vec![
                ("media.class", "Audio/Device"),
                ("device.name", name),
                ("device.description", description),
            ];
            if bluetooth {
                pairs.push(("device.api", "bluez5"));
            }
            CardGlobal::read(props(&pairs)).unwrap()
        }

        fn choice(index: i32, name: &str, unavailable: bool) -> pod::ProfileChoice {
            pod::ProfileChoice {
                index,
                name: name.to_owned(),
                description: format!("the {name} profile"),
                unavailable,
            }
        }

        /// Answers the headset's profile enumeration: off, A2DP and headset (HFP), in this order.
        fn headset_profiles(model: &mut Model) {
            for (position, (index, name)) in
                [(0, "off"), (A2DP, "a2dp-sink"), (HFP, "headset-head-unit")]
                    .into_iter()
                    .enumerate()
            {
                let position = u32::try_from(position).unwrap();
                model.device_profile_choice(HEADSET, position, choice(index, name, false));
            }
        }

        /// A model past startup with the headset (Bluetooth, described last), the built-in card,
        /// and a device that isn't a card.
        fn model() -> Model {
            let mut model = ready_model();
            model.global_added(Global::Card {
                id: HEADSET,
                card: card("bluez_card.AA_BB_CC_DD_EE_FF", "soundcore AeroFit 2", true),
            });
            model.global_added(Global::Card {
                id: BUILTIN,
                card: card("alsa_card.pci-0000_00_1f.3", "Built-in Audio", false),
            });
            model.global_added(Global::Device { id: 70 });
            model
        }

        /// Wants profiles on `model` and answers them as PipeWire does: the headset has the off,
        /// A2DP and headset profiles with A2DP active, the built-in card has one.
        fn wanted(model: &mut Model, seq: &mut i32) {
            model.request(Request::Profiles(true));
            let bindings = turn(model, seq);
            assert_eq!(bindings.bind.devices, [BUILTIN, HEADSET]);
            // a bound device's first info lists its params, and a Bluetooth card's its address
            let address = bluetooth_address(props(&[("api.bluez5.address", "aa:bb:cc:dd:ee:ff")]));
            model.device_props(HEADSET, address);
            for id in [BUILTIN, HEADSET] {
                model.device_profile_info(id, Some(listed(READ_WRITE)));
            }
            assert_eq!(model.plan().profile_enumerations, [BUILTIN, HEADSET]);
            assert!(!model.settled());
            let read = sync(model, seq);
            headset_profiles(model);
            model.device_profile(HEADSET, A2DP);
            model.device_profile_choice(BUILTIN, 0, choice(0, "analog-stereo", false));
            model.device_profile(BUILTIN, 0);
            model.sync_done(read);
            assert!(model.settled());
        }

        #[test]
        fn a_card_is_read_from_the_properties_of_an_audio_device() {
            let read = |pairs: &[(&str, &str)]| CardGlobal::read(props(pairs));
            assert_eq!(
                read(&[
                    ("media.class", "Audio/Device"),
                    ("device.name", HEADSET_NAME),
                    ("device.api", "bluez5"),
                ]),
                Some(CardGlobal {
                    name: HEADSET_NAME.to_owned(),
                    description: None,
                    bluetooth: true,
                })
            );
            assert_eq!(
                read(&[("media.class", "Video/Device"), ("device.name", "v4l2")]),
                None
            );
            assert_eq!(read(&[("media.class", "Audio/Device")]), None);
            assert_eq!(read(&[("device.name", "no class")]), None);
        }

        #[test]
        fn profiles_are_bound_read_and_listed_only_while_wanted() {
            let mut model = model();
            let mut seq = 10;
            assert_eq!(turn(&mut model, &mut seq), Bindings::default());
            assert_eq!(model.snapshot().cards, Vec::new());
            // an info that arrives while nobody wants profiles keeps nothing
            assert_eq!(model.plan_profile_enumerations(), Vec::<u32>::new());

            wanted(&mut model, &mut seq);
            let cards = model.snapshot().cards;
            let names: Vec<_> = cards.iter().map(|card| card.name.as_str()).collect();
            assert_eq!(
                names,
                [HEADSET_NAME, "alsa_card.pci-0000_00_1f.3"],
                "Bluetooth first"
            );
            let headset = &cards[0];
            assert_eq!(
                headset.bluetooth_address.as_deref(),
                Some("AA:BB:CC:DD:EE:FF")
            );
            assert_eq!(headset.description, "soundcore AeroFit 2");
            let profiles: Vec<_> = headset
                .profiles
                .iter()
                .map(|profile| (profile.name.as_str(), profile.active))
                .collect();
            assert_eq!(
                profiles,
                [
                    ("off", false),
                    ("a2dp-sink", true),
                    ("headset-head-unit", false)
                ]
            );

            model.request(Request::Profiles(false));
            let bindings = turn(&mut model, &mut seq);
            assert_eq!(bindings.unbind.devices, [BUILTIN, HEADSET]);
            assert!(model.settled());
            assert_eq!(model.snapshot().cards, Vec::new());
            model.device_profile_info(HEADSET, Some(listed(READ_WRITE | SERIAL)));
            assert_eq!(model.plan_profile_enumerations(), Vec::<u32>::new());
        }

        #[test]
        fn the_address_comes_from_the_bound_device_and_the_card_is_bluetooth_by_its_api() {
            let address = |value| bluetooth_address(props(value));
            assert_eq!(
                address(&[("api.bluez5.address", "aa:bb:cc:dd:ee:ff")]),
                Some("AA:BB:CC:DD:EE:FF".to_owned())
            );
            assert_eq!(address(&[("device.api", "bluez5")]), None);

            let mut model = model();
            let mut seq = 10;
            wanted(&mut model, &mut seq);
            assert_eq!(
                model.snapshot().cards[0].bluetooth_address.as_deref(),
                Some("AA:BB:CC:DD:EE:FF")
            );
            // the registry's global carries no address: until the device's properties say it,
            // the card is Bluetooth and first, and has none
            model.device_props(HEADSET, None);
            let cards = model.snapshot().cards;
            assert_eq!(cards[0].name, HEADSET_NAME);
            assert_eq!(cards[0].bluetooth_address, None);
        }

        #[test]
        fn a_profile_unavailable_and_a_card_without_profiles() {
            let mut model = model();
            let mut seq = 10;
            model.request(Request::Profiles(true));
            turn(&mut model, &mut seq);
            for id in [BUILTIN, HEADSET] {
                model.device_profile_info(id, Some(listed(READ_WRITE)));
            }
            model.plan_profile_enumerations();
            let read = sync(&mut model, &mut seq);
            model.device_profile_choice(HEADSET, 0, choice(0, "headset-head-unit", true));
            model.sync_done(read);
            let cards = model.snapshot().cards;
            assert_eq!(cards.len(), 1, "the built-in card lists no profile");
            assert!(!cards[0].profiles[0].available);
            assert!(!cards[0].profiles[0].active);
        }

        #[test]
        fn a_changed_profile_is_read_again_and_an_unchanged_one_is_not() {
            let mut model = model();
            let mut seq = 10;
            wanted(&mut model, &mut seq);

            model.device_profile_info(HEADSET, Some(listed(READ_WRITE)));
            assert_eq!(model.plan_profile_enumerations(), Vec::<u32>::new());
            model.device_profile_info(HEADSET, Some(listed(READ_WRITE | SERIAL)));
            assert_eq!(model.plan_profile_enumerations(), [HEADSET]);
            assert!(!model.settled(), "the answer is awaited");
            assert!(
                model
                    .snapshot()
                    .cards
                    .iter()
                    .all(|card| card.name != HEADSET_NAME)
            );
            let read = sync(&mut model, &mut seq);
            headset_profiles(&mut model);
            model.device_profile(HEADSET, HFP);
            model.sync_done(read);
            assert!(model.settled());
            let headset = &model.snapshot().cards[0];
            let active: Vec<_> = headset
                .profiles
                .iter()
                .filter(|profile| profile.active)
                .map(|profile| profile.name.as_str())
                .collect();
            assert_eq!(active, ["headset-head-unit"]);

            // an info whose Profile param isn't readable changes nothing to read
            model.device_profile_info(HEADSET, Some(listed(SERIAL)));
            assert_eq!(model.plan_profile_enumerations(), Vec::<u32>::new());
        }

        #[test]
        fn a_profile_is_chosen_by_name_and_written_by_index() {
            let mut model = model();
            let mut seq = 10;
            wanted(&mut model, &mut seq);
            let set = |model: &mut Model, card: &str, profile: &str| {
                model.request(Request::Command(Command::SetProfile {
                    card: card.to_owned(),
                    profile: profile.to_owned(),
                }));
                model.plan_writes()
            };
            assert_eq!(
                set(&mut model, HEADSET_NAME, "headset-head-unit"),
                [Write::Profile {
                    device: HEADSET,
                    index: HFP
                }]
            );
            assert_eq!(set(&mut model, HEADSET_NAME, "off").len(), 1);
            // the state isn't assumed to have followed: the profile still shows A2DP, and a request
            // back to it is written, since the switch in flight has changed it already
            assert_eq!(
                set(&mut model, HEADSET_NAME, "a2dp-sink"),
                [Write::Profile {
                    device: HEADSET,
                    index: A2DP
                }]
            );
            assert_eq!(set(&mut model, HEADSET_NAME, "nope"), []);
            assert_eq!(set(&mut model, "bluez_card.gone", "off"), []);
        }

        #[test]
        fn a_profile_is_ignored_while_none_are_wanted() {
            let mut model = model();
            model.request(Request::Command(Command::SetProfile {
                card: HEADSET_NAME.to_owned(),
                profile: "a2dp-sink".to_owned(),
            }));
            assert_eq!(model.plan_writes(), []);
        }

        #[test]
        fn a_removed_card_is_dropped() {
            let mut model = model();
            let mut seq = 10;
            wanted(&mut model, &mut seq);
            model.global_removed(HEADSET);
            let bindings = turn(&mut model, &mut seq);
            assert_eq!(bindings.dead.devices, [HEADSET]);
            assert!(
                model
                    .snapshot()
                    .cards
                    .iter()
                    .all(|card| card.name != HEADSET_NAME)
            );
            model.request(Request::Command(Command::SetProfile {
                card: HEADSET_NAME.to_owned(),
                profile: "off".to_owned(),
            }));
            assert_eq!(model.plan_writes(), []);
        }
    }
}
