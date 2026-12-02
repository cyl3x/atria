//! The state the service publishes. Plain data: no PipeWire type appears here.

use std::time::SystemTime;

use atria_core::definition::Shape;

/// A PipeWire node's global id: a sink, source or stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

/// Names the PipeWire node a [`Device`] acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DeviceId {
    /// A sink or source, with its own volume and mute.
    Node(NodeId),
    /// A sink's monitor, the default source when that names a sink ("Monitor of …"): what's
    /// recorded from the sink, with a volume and mute of its own that leave the sink's alone.
    Monitor(NodeId),
}

/// Whether a node plays or records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Shape)]
#[shape(name = "AudioDirection")]
pub enum Direction {
    /// A sink, or an application playing.
    #[default]
    Output,
    /// A source, or an application recording.
    Input,
}

/// What a sink or source is, from its form factor and icon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "AudioDeviceKind")]
pub enum DeviceKind {
    /// Speakers, built in or not: an output of form factor `internal`, `speaker`, `hifi`, `car`,
    /// `portable` or `computer`.
    Speaker,
    /// Headphones: form factor `headphone`.
    Headphones,
    /// Headphones with a microphone, input and output of one device: form factor `headset`,
    /// `hands-free` or `handset`.
    Headset,
    /// An `HDMI` or `DisplayPort` device: form factor `tv`, or an icon that names one.
    Hdmi,
    /// A microphone: an input of form factor `microphone` or `webcam`, or of `internal`, `speaker`,
    /// `hifi`, `car`, `portable` or `computer`.
    Microphone,
    /// Anything else, and what has no form factor or icon to tell.
    #[default]
    Other,
}

/// How a sink or source is connected, from `device.bus`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "AudioBus")]
pub enum DeviceBus {
    /// The machine's own: `isa`, `platform` or `i2c`.
    Internal,
    /// `usb`.
    Usb,
    /// `bluetooth`.
    Bluetooth,
    /// `pci`: a sound card, or the graphics card's HDMI audio.
    Pci,
    /// Any other bus, and a device that names none.
    #[default]
    Other,
}

/// Everything the audio service publishes, as one snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioState {
    /// Every sink, then every source, each sorted by node name. When PipeWire names a sink as the
    /// default input, its monitor is listed among the sources, named `<sink>.monitor`. Volume,
    /// mute, profile and plugged state are known for the default of each direction, and for every
    /// device while a window reads the devices.
    pub devices: Vec<Device>,
    /// The applications playing, only while a window reads the streams, and the applications
    /// recording from a source such as a microphone (a sink's monitor isn't a microphone),
    /// always; oldest first. A recording stream's volume is known only while a window reads the
    /// streams.
    pub streams: Vec<Stream>,
    /// The capture streams linked to a source (a microphone, a camera, a screen), oldest first.
    /// Read from the registry's globals alone, so it is known without binding anything.
    pub uses: Vec<Use>,
    /// The sound cards with the profiles to choose from, Bluetooth cards first, then by
    /// description and name. Empty unless a window reads the cards; a card that lists no profile
    /// isn't here.
    pub cards: Vec<Card>,
}

impl AudioState {
    /// The default output, `None` when PipeWire names none, the named node doesn't exist, or it
    /// reports no volume.
    #[must_use]
    pub fn default_output(&self) -> Option<&Device> {
        self.default_of(Direction::Output)
    }

    /// The default input, `None` under the same conditions as
    /// [`default_output`](Self::default_output).
    #[must_use]
    pub fn default_input(&self) -> Option<&Device> {
        self.default_of(Direction::Input)
    }

    fn default_of(&self, direction: Direction) -> Option<&Device> {
        self.devices
            .iter()
            .find(|device| device.direction == direction && device.default && device.has_state)
    }
}

/// A profile of a card, as PipeWire lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
#[shape(name = "AudioProfile")]
pub struct CardProfile {
    /// The profile's name, such as `a2dp-sink`, `headset-head-unit` or `off`, which
    /// `Audio.set-profile` takes.
    #[shape(rename = "id")]
    pub name: String,
    /// Such as `High Fidelity Playback (A2DP Sink)`.
    pub description: String,
    /// Whether PipeWire doesn't say it's unavailable.
    pub available: bool,
    /// Whether it is the card's profile now.
    pub active: bool,
}

/// A sound card (a PipeWire device of media class `Audio/Device`) and its profiles.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
#[shape(name = "AudioCard")]
pub struct Card {
    /// The device's `device.name`, such as `bluez_card.AA_BB_CC_DD_EE_FF`, which
    /// `Audio.set-profile` takes.
    #[shape(rename = "id")]
    pub name: String,
    /// The device's `device.description`, else its name.
    pub description: String,
    /// The Bluetooth device's address, such as `AA:BB:CC:DD:EE:FF`, as `BluetoothDevice.address`
    /// writes it; meaningful while `has-bluetooth-address`.
    #[shape(
        has_doc = "Whether it is a Bluetooth device; `bluetooth-address` is meaningful only then."
    )]
    pub bluetooth_address: Option<String>,
    /// The card's profiles in PipeWire's order.
    pub profiles: Vec<CardProfile>,
}

/// The kind of source an application captures from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "PrivacyKind")]
pub enum UseKind {
    /// A source of audio: a microphone, or any other audio source (not a sink's monitor).
    #[default]
    Microphone,
    /// A video source that belongs to a device (it has a `device.id`): a camera.
    Camera,
    /// A video source a client made, such as the one xdg-desktop-portal-wlr offers for a shared
    /// screen.
    Screen,
}

/// An application capturing from a microphone, a camera or a screen: a capture stream linked to a
/// source.
#[derive(Debug, Clone, PartialEq)]
pub struct Use {
    /// The capture stream's node: the same id as the [`Stream`] of a microphone.
    pub id: NodeId,
    /// What is captured.
    pub kind: UseKind,
    /// `application.name`, else the stream's description, else its name: the application that
    /// receives the capture, never xdg-desktop-portal-wlr for a screen.
    pub app: String,
    /// What to look the application's icon up by: its Flatpak id when the process is in a sandbox
    /// (read by the service after the PipeWire thread reports), else `app` in lower case.
    pub app_id: String,
    /// The process that owns the stream's connection, as PipeWire's socket credentials say;
    /// `None` when the client's global doesn't say. For an application that talks the `PulseAudio`
    /// protocol this is the `PulseAudio` server's, not the application's.
    pub pid: Option<u32>,
    /// The source's description, such as `Built-in Microphone`; empty for a screen.
    pub device: String,
    /// When the service first saw the stream linked. A capture already running when the service
    /// starts or restarts began then.
    pub started_at: SystemTime,
}

/// An application playing or recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    /// Its node, which [`DeviceId::Node`] names for volume and mute.
    pub id: NodeId,
    /// `object.serial`, which a freed global id's next owner doesn't share; `None` for a node
    /// without one.
    pub serial: Option<u64>,
    /// Whether it plays or records.
    pub direction: Direction,
    /// `application.name`, else the node's description, else its name.
    pub app: String,
    /// `media.name`, such as a track's title; empty without.
    pub media: String,
    /// Whether `volume` and `muted` are known.
    pub has_state: bool,
    /// On the scale of [`Device::volume`]; 0 while unknown.
    pub volume: f32,
    /// Whether it's muted.
    pub muted: bool,
}

/// One of a sink's or source's ports, such as headphones or speakers: a route of its sound card
/// that can serve it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
#[shape(name = "AudioPort")]
pub struct Port {
    /// The route's name, such as `analog-output-headphones`, which `Audio.set-port` takes.
    pub id: String,
    /// Such as `Headphones`; the name when PipeWire gives none.
    pub description: String,
    /// Whether the port says it's unplugged.
    pub unplugged: bool,
    /// Whether it is the port in use.
    pub active: bool,
}

/// A sink or source as the shell shows it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the library's AudioDevice field by field"
)]
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// What the actions name to change it.
    pub id: DeviceId,
    /// PipeWire's node name, such as `alsa_output.pci-0000_00_1f.3.analog-stereo`, which
    /// `Audio.set-default` takes. A monitor's is its sink's with `.monitor`.
    pub name: String,
    /// Whether it's an output or an input.
    pub direction: Direction,
    /// What to show, such as `Built-in Audio Analog Stereo`: the node's description, else its nick,
    /// else its name.
    pub description: String,
    /// `device.profile.description`, such as `High Fidelity Playback (A2DP Sink)`, which also
    /// tells apart the ports of one card; empty when the node has none or while `has_state` is
    /// false.
    pub profile: String,
    /// Whether it's the default of its direction.
    pub default: bool,
    /// Whether its port is unplugged: the active route of its device says so (`pactl` lists the
    /// port as "not available"). False when unknown.
    pub unplugged: bool,
    /// Whether the node is read: `volume`, `muted`, `profile` and `unplugged` are real.
    pub has_state: bool,
    /// The mean of the channels' volumes on the cubic scale people expect: 0 silent, 1 full
    /// (100 %), above 1 when the device is boosted, up to 1.5; 0 while unknown.
    pub volume: f32,
    /// Whether it's muted. The volume stays as it was.
    pub muted: bool,
    /// What it is: speakers, headphones and so on. PipeWire's registry lists none of the
    /// properties it comes from, so like `profile` it is known while `has_state`, and `Other`
    /// before.
    pub kind: DeviceKind,
    /// How it's connected; `Other` while `has_state` is false.
    pub bus: DeviceBus,
    /// `device.icon-name`, such as `audio-headset-bluetooth`; empty when PipeWire gives none or
    /// while `has_state` is false.
    pub icon_name: String,
    /// The Bluetooth device's address, such as `AA:BB:CC:DD:EE:FF`, as `BluetoothDevice.address`
    /// writes it; known while `has_state`, as `profile` is.
    pub bluetooth_address: Option<String>,
    /// The routes of its card that serve it, in PipeWire's order; empty while `has_state` is
    /// false and for a device without routes.
    pub ports: Vec<Port>,
}
