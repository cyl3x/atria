//! What the `Audio` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`AudioState`] onto them, its actions and its events.

use atria_core::definition::{Action, Event, Project, Shape, View};

use crate::state::{Card, Device, DeviceBus, DeviceKind, Port, Stream};
use crate::{AudioState, DeviceId, Direction};

/// A sink or source.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct AudioDevice {
    /// PipeWire's node name, such as `alsa_output.pci-0000_00_1f.3.analog-stereo`, which
    /// `Audio.set-default`, `set-volume` and `set-muted` take. When a sink is the default input
    /// (recording what plays), its monitor is an input with the sink's name and `.monitor`.
    pub id: String,
    /// Whether it is an output or an input.
    pub direction: Direction,
    /// What to show, such as `Built-in Audio Analog Stereo`.
    pub description: String,
    /// `device.profile.description`, such as `High Fidelity Playback (A2DP Sink)`; it also tells
    /// the ports of one card apart, such as `HDMI / DisplayPort 3 Output`. Empty when the device
    /// has none or while no window reads `devices`, for a device that isn't a default.
    pub profile: String,
    /// Whether it is the default of its direction.
    pub default: bool,
    /// Whether its port is unplugged (`pactl` says "not available"); false for a device that
    /// isn't read.
    pub unplugged: bool,
    /// A fraction: 0 is silent and 1 is 100 %. A boosted device shows more than 1, up to 1.5. 0
    /// for a device that isn't read.
    pub volume: f32,
    /// Whether it is muted.
    pub muted: bool,
    /// What it is, from PipeWire's form factor, icon name and the direction; `other` when they
    /// say nothing, and for a device that isn't read: PipeWire tells these only of a device that
    /// is read.
    pub kind: DeviceKind,
    /// How it is connected, from `device.bus`; `other` when it says nothing or for a device that
    /// isn't read.
    pub bus: DeviceBus,
    /// PipeWire's `device.icon-name`, such as `audio-headset-bluetooth`, an icon name for
    /// `Icons.icon`; empty when PipeWire gives none or for a device that isn't read.
    pub icon_name: String,
    /// The Bluetooth device's address, such as `AA:BB:CC:DD:EE:FF`, as `BluetoothDevice.address`
    /// writes it; meaningful while `has-bluetooth-address`.
    #[shape(has_doc = "Whether it is a Bluetooth device that is read.")]
    pub bluetooth_address: Option<String>,
    /// The ports of its sound card that serve it, such as headphones and speakers, in PipeWire's
    /// order; the ids stay put. Empty for a device that isn't read and for a device without ports,
    /// such as a Bluetooth sink or a virtual one.
    pub ports: Vec<Port>,
}

/// An application playing or recording.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct AudioStream {
    /// Its `object.serial` as a string, which `Audio.set-volume` and `set-muted` take; its node's
    /// id for a node without one.
    pub id: String,
    /// Whether it plays or records.
    pub direction: Direction,
    /// The application's name, else the stream's.
    pub app: String,
    /// What it plays, such as a track's title; empty when it doesn't say.
    pub media: String,
    /// Whether `volume` and `muted` are known.
    pub known: bool,
    /// A fraction, as `AudioDevice.volume`; 0 while `known` is false.
    pub volume: f32,
    /// Whether it is muted.
    pub muted: bool,
}

/// The devices to choose from, the applications playing and recording, and the defaults, from the
/// audio service on PipeWire.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Audio", availability = "PipeWire")]
pub struct AudioView {
    /// Every output, then every input, each sorted by node name; the ids stay put. Reading it
    /// makes every device's volume, mute, kind, profile, ports and plugged state known, which only
    /// the defaults have otherwise.
    #[view(key = id, watched)]
    pub devices: Vec<AudioDevice>,
    /// PipeWire's default output, a copy of its row of `devices`; meaningful while `has-sink`.
    #[view(
        has_doc = "Whether PipeWire names a default output that exists and whose volume is known."
    )]
    pub sink: Option<AudioDevice>,
    /// PipeWire's default input, a copy of its row of `devices`; meaningful while `has-source`.
    #[view(
        has_doc = "Whether PipeWire names a default input that exists and whose volume is known."
    )]
    pub source: Option<AudioDevice>,
    /// The applications playing, and the applications recording from a microphone or another
    /// source (not a sink's monitor); oldest first.
    #[view(key = id, watched)]
    pub streams: Vec<AudioStream>,
    /// The sound cards that list profiles, such as a Bluetooth headset's A2DP and headset (HFP)
    /// profiles: Bluetooth cards first, then by description and id; the ids stay put.
    #[view(key = name, watched)]
    pub cards: Vec<Card>,
}

impl Project<AudioState> for AudioView {
    fn project(state: &AudioState, (): &()) -> Self {
        Self {
            devices: state.devices.iter().map(device).collect(),
            sink: state.default_output().map(device),
            source: state.default_input().map(device),
            streams: state.streams.iter().map(stream).collect(),
            cards: state.cards.clone(),
        }
    }
}

/// Sets the volume of the device or stream `node-id` to `volume`, a fraction like
/// `AudioDevice.volume`: 1 is 100 %, and a value above 1.5 is 1.5. The channels keep their balance.
/// A `volume` that isn't a number is ignored, and so is a `node-id` that isn't known. A newer value
/// for a node replaces one that waits.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = node_id)]
pub struct SetVolume {
    /// The `id` of an `AudioDevice` or an `AudioStream`: a PipeWire node is either, so it is
    /// `node-id` and not one row's id.
    pub node_id: String,
    /// The volume, as a fraction.
    pub volume: f32,
}

/// Mutes or unmutes the device or stream `node-id`; the volume stays. A `node-id` that isn't known
/// is ignored. A newer value for a node replaces one that waits.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = node_id)]
pub struct SetMuted {
    /// The `id` of an `AudioDevice` or an `AudioStream`: a PipeWire node is either, so it is
    /// `node-id` and not one row's id.
    pub node_id: String,
    /// Whether it is muted.
    pub muted: bool,
}

/// Chooses the device `device-id` as the default of its direction, as `wpctl set-default` does;
/// `sink` or `source` follows once PipeWire has made the change. Ignored for a stream and for a
/// monitor.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = none)]
pub struct SetDefault {
    /// The device's `AudioDevice.id`.
    pub device_id: String,
}

/// Switches the device `device-id` to its port `port-id`, such as from the speakers to the
/// headphones, and PipeWire's session manager remembers it, as `pavucontrol` does; `ports` follows
/// once PipeWire has made the change. The port keeps the volume and mute it has. A device or port
/// that isn't listed, the port in use, an unplugged port, and a device whose ports are read again
/// are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = device_id)]
pub struct SetPort {
    /// The `id` of an `AudioDevice`.
    pub device_id: String,
    /// The `id` of one of its `AudioPort`s.
    pub port_id: String,
}

/// Makes the profile `profile-id` the profile of the card `card-id`, and PipeWire's session manager
/// remembers it, as `pavucontrol` does; `cards` follows once PipeWire has made the change. A card
/// or profile `cards` doesn't list is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = card_id)]
pub struct SetProfile {
    /// The card's `AudioCard.id`.
    pub card_id: String,
    /// The profile's `AudioProfile.id`.
    pub profile_id: String,
}

/// The default output's volume or mute changed, whoever changed it (a key, a mixer, another
/// program). Never for the first state after the service starts, for a device that appears, or
/// when the default switches to another device.
#[derive(Debug, Clone, PartialEq, Event)]
pub struct SinkChanged {
    /// Its volume, a fraction like `AudioDevice.volume`.
    pub volume: f32,
    /// Whether it is muted.
    pub muted: bool,
}

/// The default input's volume or mute changed, as `audio-sink-changed` says of the output.
#[derive(Debug, Clone, PartialEq, Event)]
pub struct SourceChanged {
    /// Its volume, a fraction like `AudioDevice.volume`.
    pub volume: f32,
    /// Whether it is muted.
    pub muted: bool,
}

/// The default output's mute changed; its volume may be the same. Sent next to
/// `audio-sink-changed`: a volume change that leaves the mute alone calls only the `-changed`
/// handler.
#[derive(Debug, Clone, PartialEq, Event)]
pub struct SinkMuteChanged {
    /// Whether it is muted.
    pub muted: bool,
}

/// The default input's mute changed; its volume may be the same. Sent next to
/// `audio-source-changed`.
#[derive(Debug, Clone, PartialEq, Event)]
pub struct SourceMuteChanged {
    /// Whether it is muted.
    pub muted: bool,
}

/// How the default device of one direction moved between two states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Moved {
    pub(crate) volume: f32,
    pub(crate) muted: bool,
    /// The mute changed, not only the volume.
    pub(crate) mute_changed: bool,
}

/// What `after` changed of the defaults next to the state `before` of the same run: for each
/// direction, the same default device with another volume or mute.
pub(crate) fn moved(before: &AudioState, after: &AudioState) -> (Option<Moved>, Option<Moved>) {
    let changed = |before: Option<&Device>, after: Option<&Device>| {
        let (before, after) = (before?, after?);
        (before.id == after.id
            && ((before.volume - after.volume).abs() > f32::EPSILON || before.muted != after.muted))
            .then_some(Moved {
                volume: after.volume,
                muted: after.muted,
                mute_changed: before.muted != after.muted,
            })
    };
    (
        changed(before.default_output(), after.default_output()),
        changed(before.default_input(), after.default_input()),
    )
}

/// The node of the device or stream whose row id is `id`.
pub(crate) fn node_of(state: &AudioState, id: &str) -> Option<DeviceId> {
    state
        .devices
        .iter()
        .find(|device| device.name == id)
        .map(|device| device.id)
        .or_else(|| {
            state
                .streams
                .iter()
                .find(|stream| row_id(stream) == id)
                .map(|stream| DeviceId::Node(stream.id))
        })
}

fn device(device: &Device) -> AudioDevice {
    AudioDevice {
        id: device.name.clone(),
        direction: device.direction,
        description: device.description.clone(),
        profile: device.profile.clone(),
        default: device.default,
        unplugged: device.unplugged,
        volume: device.volume,
        muted: device.muted,
        kind: device.kind,
        bus: device.bus,
        icon_name: device.icon_name.clone(),
        bluetooth_address: device.bluetooth_address.clone(),
        ports: device.ports.clone(),
    }
}

/// PipeWire hands a freed global id out again, so a row made for one stream can't name the next
/// owner of its id.
fn row_id(stream: &Stream) -> String {
    stream.serial.unwrap_or(u64::from(stream.id.0)).to_string()
}

fn stream(stream: &Stream) -> AudioStream {
    AudioStream {
        id: row_id(stream),
        direction: stream.direction,
        app: stream.app.clone(),
        media: stream.media.clone(),
        known: stream.has_state,
        volume: stream.volume,
        muted: stream.muted,
    }
}

/// The direction and name of the device `id` names, to choose as the default; `None` for an id
/// that isn't a device, and for a monitor, which is the default input already and no sink can be
/// chosen as one.
pub(crate) fn default_choice<'a>(state: &'a AudioState, id: &str) -> Option<(Direction, &'a str)> {
    let device = state.devices.iter().find(|device| device.name == id)?;
    matches!(device.id, DeviceId::Node(_)).then_some((device.direction, &device.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeId;
    use crate::state::CardProfile;

    fn sink() -> Device {
        Device {
            id: DeviceId::Node(NodeId(40)),
            name: "sink".into(),
            direction: Direction::Output,
            description: "Speakers".into(),
            profile: "Speaker".into(),
            default: true,
            unplugged: false,
            has_state: true,
            volume: 0.5,
            muted: false,
            kind: DeviceKind::Speaker,
            bus: DeviceBus::Pci,
            icon_name: "audio-card-analog-pci".into(),
            bluetooth_address: None,
            ports: Vec::new(),
        }
    }

    fn state() -> AudioState {
        AudioState {
            devices: vec![
                sink(),
                Device {
                    id: DeviceId::Node(NodeId(41)),
                    name: "source".into(),
                    direction: Direction::Input,
                    default: true,
                    ..sink()
                },
                Device {
                    id: DeviceId::Monitor(NodeId(40)),
                    name: "sink.monitor".into(),
                    direction: Direction::Input,
                    default: false,
                    ..sink()
                },
            ],
            streams: vec![
                Stream {
                    id: NodeId(50),
                    serial: Some(900),
                    direction: Direction::Output,
                    app: "Firefox".into(),
                    media: "A video".into(),
                    has_state: true,
                    volume: 0.25,
                    muted: true,
                },
                Stream {
                    id: NodeId(51),
                    serial: None,
                    direction: Direction::Input,
                    app: "Meeting".into(),
                    media: String::new(),
                    has_state: false,
                    volume: 0.0,
                    muted: false,
                },
            ],
            uses: Vec::new(),
            cards: Vec::new(),
        }
    }

    fn project(state: &AudioState) -> AudioView {
        AudioView::project(state, &())
    }

    #[test]
    fn the_view_lists_devices_and_streams_by_their_ids() {
        let view = project(&state());
        let ids: Vec<_> = view
            .devices
            .iter()
            .map(|device| device.id.as_str())
            .collect();
        assert_eq!(ids, ["sink", "source", "sink.monitor"]);
        let ids: Vec<_> = view
            .streams
            .iter()
            .map(|stream| stream.id.as_str())
            .collect();
        assert_eq!(ids, ["900", "51"]);
        assert_eq!(view.streams[0].app, "Firefox");
        assert!(view.streams[0].muted);
        assert_eq!(view.sink.map(|sink| sink.id), Some("sink".into()));
        assert_eq!(view.source.map(|source| source.id), Some("source".into()));
    }

    #[test]
    fn a_default_without_a_known_volume_is_none() {
        let mut state = state();
        state.devices[0].has_state = false;
        let view = project(&state);
        assert_eq!(view.sink, None);
        assert!(view.source.is_some());
        assert_eq!(view.devices.len(), 3, "the device itself stays listed");
    }

    #[test]
    fn a_row_id_names_a_device_or_a_stream() {
        let state = state();
        assert_eq!(node_of(&state, "sink"), Some(DeviceId::Node(NodeId(40))));
        assert_eq!(
            node_of(&state, "sink.monitor"),
            Some(DeviceId::Monitor(NodeId(40)))
        );
        assert_eq!(node_of(&state, "900"), Some(DeviceId::Node(NodeId(50))));
        assert_eq!(node_of(&state, "51"), Some(DeviceId::Node(NodeId(51))));
        assert_eq!(node_of(&state, "gone"), None);
    }

    #[test]
    fn a_row_id_of_a_stream_that_is_gone_names_nothing_once_its_global_id_is_reused() {
        let mut state = state();
        let old = stream(&state.streams[0]).id;
        state.streams[0].serial = Some(901);
        assert_eq!(node_of(&state, &old), None);
        assert_eq!(node_of(&state, "901"), Some(DeviceId::Node(NodeId(50))));
    }

    #[test]
    fn only_a_sink_or_source_is_chosen_as_a_default() {
        let state = state();
        let choose = |id: &str| default_choice(&state, id);
        assert_eq!(choose("source"), Some((Direction::Input, "source")));
        assert_eq!(choose("sink.monitor"), None, "a monitor");
        assert_eq!(choose("900"), None, "a stream");
        assert_eq!(choose("gone"), None);
    }

    #[test]
    fn a_volume_or_mute_change_of_a_default_is_a_move() {
        let before = state();
        let mut louder = state();
        louder.devices[0].volume = 0.6;
        assert_eq!(
            moved(&before, &louder),
            (
                Some(Moved {
                    volume: 0.6,
                    muted: false,
                    mute_changed: false
                }),
                None
            )
        );
        let mut muted = state();
        muted.devices[1].muted = true;
        assert_eq!(
            moved(&before, &muted),
            (
                None,
                Some(Moved {
                    volume: 0.5,
                    muted: true,
                    mute_changed: true
                })
            )
        );
        assert_eq!(moved(&before, &before.clone()), (None, None));
    }

    #[test]
    fn another_default_or_a_device_that_appears_is_no_move() {
        let before = state();
        let mut switched = state();
        switched.devices[0].default = false;
        switched.devices.push(Device {
            id: DeviceId::Node(NodeId(42)),
            name: "headphones".into(),
            volume: 0.9,
            muted: true,
            ..sink()
        });
        assert_eq!(
            moved(&before, &switched),
            (None, None),
            "the default switched"
        );

        let mut appeared = AudioState::default();
        appeared.devices.push(sink());
        assert_eq!(moved(&AudioState::default(), &appeared), (None, None));
        assert_eq!(moved(&before, &AudioState::default()), (None, None));
    }

    #[test]
    fn a_node_without_a_state_has_no_volume_to_change() {
        let before = state();
        let mut unread = state();
        unread.devices[0].has_state = false;
        unread.devices[0].volume = 0.0;
        assert_eq!(moved(&before, &unread), (None, None));
        assert_eq!(moved(&unread, &before), (None, None));
    }

    fn headset() -> Card {
        Card {
            name: "bluez_card.AA_BB_CC_DD_EE_FF".into(),
            description: "soundcore AeroFit 2".into(),
            bluetooth_address: Some("AA:BB:CC:DD:EE:FF".into()),
            profiles: vec![
                CardProfile {
                    name: "a2dp-sink".into(),
                    description: "High Fidelity Playback (A2DP Sink)".into(),
                    available: true,
                    active: true,
                },
                CardProfile {
                    name: "headset-head-unit".into(),
                    description: "Headset Head Unit (HSP/HFP)".into(),
                    available: false,
                    active: false,
                },
            ],
        }
    }

    fn builtin() -> Card {
        Card {
            name: "alsa_card.pci-0000_00_1f.3".into(),
            description: "Built-in Audio".into(),
            bluetooth_address: None,
            profiles: Vec::new(),
        }
    }

    #[test]
    fn the_view_lists_cards_by_id_with_their_profiles() {
        let view = AudioView::project(
            &AudioState {
                cards: vec![headset(), builtin()],
                ..AudioState::default()
            },
            &(),
        );
        let ids: Vec<_> = view.cards.iter().map(|card| card.name.as_str()).collect();
        assert_eq!(
            ids,
            ["bluez_card.AA_BB_CC_DD_EE_FF", "alsa_card.pci-0000_00_1f.3"]
        );
        let bluetooth = &view.cards[0];
        assert_eq!(
            bluetooth.bluetooth_address.as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );
        let profiles: Vec<_> = bluetooth
            .profiles
            .iter()
            .map(|profile| (profile.name.as_str(), profile.available, profile.active))
            .collect();
        assert_eq!(
            profiles,
            [
                ("a2dp-sink", true, true),
                ("headset-head-unit", false, false)
            ]
        );
        assert_eq!(view.cards[1].bluetooth_address, None);
    }
}
