//! The audio service: PipeWire's sinks and sources with their volume and mute, the applications
//! playing and recording, the sound cards' profiles, and who captures a microphone, a camera or a
//! screen, with the actions that change them.
//!
//! [`Audio`] is an actor on atria-core's runtime. It publishes one [`AudioState`], which three
//! globals of the `@atria` library show: `Audio` ([`AudioView`], `ui/audio.slint`),
//! `AudioProfiles` ([`AudioProfilesView`], `ui/audioprofiles.slint`) and `Privacy`
//! ([`PrivacyView`], `ui/privacy.slint`). pipewire-rs runs on a thread of its own, started per
//! run, because its objects can't move between threads; its reports come in as a stream the
//! runtime follows. PipeWire's types stay inside this crate: the state is plain data.
//!
//! Volumes live where PipeWire keeps them and are written the way its own tools write them;
//! `volume.rs` has the rules.
//!
//! # Notes
//!
//! - **Thread:** each run starts a thread named `pipewire` with pipewire-rs's loop, which the
//!   runtime follows as a stream of reports. Requests (an action, whether the devices, the streams
//!   or the cards are read) reach it through `pipewire::channel`; its reports (a state, a failure)
//!   go back over a tokio channel. Listeners only record into a plain-data model. After each turn
//!   of the loop the thread plans in one place (`Model::plan`): it binds, drops, reads, writes,
//!   syncs, and reports, outside any callback: no listener runs into a borrowed model, and no
//!   object is dropped inside its own callback. A panic must not leave a callback, where it aborts
//!   the process: pods go through libspa's parser under `catch_unwind` (it panics on some malformed
//!   ones), and a device's change mask is read raw (pipewire-rs's accessor panics on bits it
//!   doesn't know). A panic anywhere else on the thread ends the run as a failure.
//! - **Connection:** the service connects to the socket path it's given (`AudioConfig::system()`
//!   finds it as libpipewire does) and hands libpipewire the connected descriptor, since
//!   libpipewire prefers `$PIPEWIRE_REMOTE` to a path it's given. The client context runs without
//!   `module-rt`, which starts an RTKit thread and renices the caller for audio processing the
//!   service doesn't do.
//! - **Registry** of nodes, devices, metadata, and links. The first state is published after two
//!   core round trips and a sync after the objects bound meanwhile, so it is complete, and it ends
//!   the start. Later states are published only while everything wanted is bound and read.
//! - **Bind on demand:** the `default` metadata, the nodes it names as default sink and source,
//!   and their devices (`device.id`); while a window reads `Audio.devices`, also every sink and
//!   source with their devices, and while one reads `Audio.streams`, every playing and recording
//!   stream. Bindings are kept by global id, so an object that stays wanted is never rebound; a
//!   removed global is dropped before its id can be bound again.
//! - **Device routes are read, not subscribed to:** whenever a device's info shows new flags on its
//!   `Route` param (the serial flag flips with every change), the service enumerates the routes
//!   again. A subscription delivers them once: for a device a client exports, as WirePlumber
//!   exports every ALSA and Bluetooth card, PipeWire asks the client for the changed params and
//!   drops the asynchronous answer (`emit_params` in `impl-device.c`). Node params come from a
//!   cache on PipeWire's side, so node subscriptions work.
//! - **Card profiles on demand:** while a window reads `AudioProfiles.cards`, every device of media
//!   class `Audio/Device` (a sound card: `device.name`, `device.description`, and for Bluetooth
//!   `device.api` and the bound device's `api.bluez5.address`) is bound, whether or not a node of
//!   it is shown, and its `EnumProfile` and `Profile` params are read; otherwise none of them is
//!   bound for it, read, or kept. They are read like the routes and for the same reason, not
//!   subscribed to: whenever a device's info shows new flags on its `Profile` or `EnumProfile`
//!   param the service enumerates them again, which is how a switch between a Bluetooth headset's
//!   A2DP and headset (HFP) profiles, by `set-profile` or by anything else, reaches the state. A
//!   card that lists no profile isn't published. `SetProfile` looks the profile up by name on the
//!   card among the ones last read and writes the device's `Profile` param with its index and
//!   `save` set, so WirePlumber remembers it, as `pavucontrol` does; one for an unknown card or
//!   profile is logged and dropped. A request for the profile the card shows is written too: a
//!   switch in flight has changed it already, and PipeWire ignores a request for the profile it
//!   has. PipeWire with WirePlumber owns the profiles, not BlueZ, so this service does the switch.
//!   The headless session's PipeWire has no sound card: only a real headset shows a switch.
//! - **Ports:** a bound device's routes (`EnumRoute`, read with `Route` and so no new read or
//!   subscription) that list its node's `card.profile.device` are its `ports`, in the order
//!   PipeWire lists them: `id` is the route's `name` (`analog-output-headphones`), `description`
//!   its description, else the name, `unplugged` as the device's own reading (the active route's
//!   availability, else the route's), `active` the route the `Route` param names for the card
//!   profile device. A route without a name or index isn't listed. A device that isn't known, a
//!   monitor, and a node of no card (a Bluetooth sink, a virtual one) have none. `set-port` looks
//!   the port up by `id` among them, as `set-profile` does the profile, and writes the card's
//!   `Route` param with the route's index, the card profile device and `save`, as a volume write
//!   does but without props: the route keeps the volume and mute it has, which PipeWire or
//!   WirePlumber restores for it, and the old route's aren't carried over. The port in use, an
//!   unplugged port, an unknown port, and a device read again after a write (no ports are listed
//!   then) are logged and ignored. The published state follows once the card has been read again,
//!   as after a volume write.
//! - **Default sink and source:** the `default` metadata object. Read `default.audio.sink` and
//!   `default.audio.source` (current), typed `Spa:String:JSON` with the value `{"name": …}`,
//!   resolved by `node.name`, including nodes that appear later. Choosing a default writes
//!   `default.configured.audio.sink` or `.source` (`{"name": …}`, as `wpctl set-default` does);
//!   WirePlumber makes it the default while the node exists, and the current default's change
//!   confirms it.
//! - **A sink as the default source:** WirePlumber lets `default.audio.source` name a sink
//!   (pavucontrol's "Monitor of …"); recording then reads the sink's monitor ports. Such a node
//!   (`media.class` `Audio/Sink`) is published as an extra input device named `<sink>.monitor` (as
//!   `pactl` names it), the default input, with its monitor's volume and mute, `monitorVolumes` and
//!   `monitorMute` in the node's `Props`, which audioconvert applies to the monitor ports alone, as
//!   pipewire-pulse does for monitor sources; never on a route. Its node is `DeviceId::Monitor`, so
//!   an action for it can't reach the sink's own volume when the same node is the default sink
//!   (`DeviceId::Node`).
//! - **Kind, bus and icon:** a bound node's properties `device.form-factor`, `device.bus` and
//!   `device.icon-name` (the registry lists none of them) give a row its `kind`, `bus` and
//!   `icon-name`, so they are known for a bound node (the defaults, and every device while a window
//!   reads `Audio.devices`); `kind.rs` has the mapping of form factors (and icon names where a form
//!   factor is missing) onto the kinds, with the direction deciding
//!   between a speaker and a microphone.
//! - **Lists:** one `devices` list: the sinks, then the sources (`media.class` `Audio/Sink`,
//!   `Audio/Source` and their subclasses) from the registry, each sorted by node name; a row's `id`
//!   is the node name, `default` marks the default of its direction, and `sink` and `source` repeat
//!   the defaults (PipeWire's own concept) while their volume is known. A row's volume, mute,
//!   profile and plugged state are known while its node is bound: the defaults, and every
//!   device while a window reads `Audio.devices`; their `device.profile.description`, and whether
//!   their port is unavailable (`pactl`'s "not available"), come from bound nodes and devices. A
//!   port is unplugged when the active route of its card profile device says so, or when no route
//!   is active for it and every route the device enumerates (`EnumRoute`, read with `Route`) for
//!   that card profile device says so: WirePlumber activates no route for a port that isn't there,
//!   and a card with a node per port (a UCM card's HDMI 1 to 3, Headphones, Speaker) has such nodes
//!   beside the active one. `streams` holds the playing streams (`Stream/Output/Audio`) while bound
//!   and their volume is known, and the recording ones always, oldest first by `object.serial`
//!   (PipeWire hands a freed global id out again); a stream's `id` is that serial as a string, and its
//!   volume and mute are on the node's `Props`. `set-volume`, `set-muted` and `set-default` take a
//!   row's `id`, find its node in the latest state, and send the node's request; `set-default`
//!   ignores streams and monitors. A volume is a fraction: 1 is 100 %, and a boosted device shows
//!   more, up to 1.5.
//! - **Who records:** a `Stream/Input/Audio` linked to an `Audio/Source` is a stream with the
//!   direction input, read from the links' global properties (`link.output.node`,
//!   `link.input.node`) without binding anything (its volume only while a window reads
//!   `Audio.streams` and it is bound); a sink's monitor recorded isn't a microphone.
//! - **Who captures:** [`AudioState::uses`] lists every capture stream linked to a source from the
//!   same links, a qualified class (`Stream/Input/Audio/Internal`) included: a `Stream/Input/Audio`
//!   linked to an `Audio/Source` is a microphone, a `Stream/Input/Video` linked to a `Video/Source`
//!   with a `device.id` a camera, and one linked to a video source without (a client made it, as
//!   xdg-desktop-portal-wlr does) a screen. The row names the stream's application, so a shared
//!   screen shows who receives it, never the portal. Nothing is bound: the registry's globals
//!   carry every key used (`media.class`, `device.id`, `application.name`, `client.id`, and the
//!   client's `pipewire.sec.pid`). A link is "in use" even while its stream is paused, so the
//!   list errs towards showing. The oldest link of a stream sets its `started_at`. The thread's
//!   registry starts with the service, so a capture already running then starts there.
//! - **Relays:** a capture stream that feeds a source of its own (the capture side of a loopback,
//!   as WirePlumber makes for a Bluetooth headset in HFP, or of a filter chain or an echo
//!   canceller) is no second recording while a listed capture records that source: the recorder
//!   is the use, shown with the device it records from. `node.link-group` and `node.virtual`
//!   aren't registry globals (only a bound node has them), so a relay is paired by `client.id`: a
//!   `Source` of the stream's own client that isn't the source it records, and, when that source
//!   has a `device.id`, the same device as the source the stream records (one client hosts the
//!   loopbacks of every headset). A relay nobody records stays listed, since the microphone is
//!   open into a source its own process may read, and so does a client's stream with no source of
//!   its own beside it, whatever qualified class it sets. Relays drop one at a time, so a chain of
//!   them leaves the application at its end.
//! - **Errors:** core errors with `ENOENT` aren't fatal; PipeWire sends them for objects that are
//!   gone. Every other core error ends the run: `EPIPE` on the core (PipeWire went away) as
//!   `Unavailable`, the rest as `Retry`.
//! - **Reconnect:** a missing or refusing socket and a lost connection are `Unavailable`.
//!   `retry_when` watches the socket's directory with inotify, as sway's does, and the service
//!   restarts once the socket takes connections or is created again; a socket left behind by a killed
//!   PipeWire refuses connections and doesn't count. Without a runtime directory the service
//!   is not configured.
//! - **Actions** wait in the queue until a run is ready, so one sent during a restart applies to
//!   the new run's nodes. A volume or mute for a node waits for none before it: the newest one per
//!   node replaces one that waits. One for a node that isn't bound (a default; any sink, source
//!   while a window reads `Audio.devices`, any stream while one reads `Audio.streams`) is ignored,
//!   and one for a monitor that isn't the default source's.
//! - **Hotplug** (headsets, HDMI) is tested on real hardware only: the headless session's PipeWire
//!   has no sound card.

mod error;
mod identity;
mod kind;
mod model;
mod pod;
mod privacy;
mod profiles;
mod service;
mod socket;
mod state;
mod thread;
mod view;
mod volume;

pub use error::Error;
pub use privacy::{PrivacyUse, PrivacyView};
pub use profiles::{AudioProfilesView, SetProfile};
pub use service::{Audio, AudioConfig};
pub use state::{
    AudioState, Card, CardProfile, Device, DeviceBus, DeviceId, DeviceKind, Direction, NodeId,
    Port, Stream, Use, UseKind,
};
pub use view::{
    AudioDevice, AudioStream, AudioView, SetDefault, SetMuted, SetPort, SetVolume, SinkChanged,
    SinkMuteChanged, SourceChanged, SourceMuteChanged,
};
