# Audio

A global of the `@atria` library, declared in `audio.slint`.

The devices to choose from, the applications playing and recording, and the defaults, from the
audio service on PipeWire.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches PipeWire; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `devices` | `in` | \[[`AudioDevice`](AudioDevice.md)\] | Every output, then every input, each sorted by node name; the ids stay put. Reading it makes every device's volume, mute, kind, profile, ports and plugged state known, which only the defaults have otherwise.<br><br>Kept current only while a counting window reads it. |
| `has-sink` | `in` | `bool` | Whether PipeWire names a default output that exists and whose volume is known. |
| `sink` | `in` | [`AudioDevice`](AudioDevice.md) | PipeWire's default output, a copy of its row of `devices`; meaningful while `has-sink`. |
| `has-source` | `in` | `bool` | Whether PipeWire names a default input that exists and whose volume is known. |
| `source` | `in` | [`AudioDevice`](AudioDevice.md) | PipeWire's default input, a copy of its row of `devices`; meaningful while `has-source`. |
| `streams` | `in` | \[[`AudioStream`](AudioStream.md)\] | The applications playing, and the applications recording from a microphone or another source (not a sink's monitor); oldest first.<br><br>Kept current only while a counting window reads it. |
| `cards` | `in` | \[[`AudioCard`](AudioCard.md)\] | The sound cards that list profiles, such as a Bluetooth headset's A2DP and headset (HFP) profiles: Bluetooth cards first, then by description and id; the ids stay put.<br><br>Kept current only while a counting window reads it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-volume(node-id: string, volume: float)` | setter on `node-id` | Sets the volume of the device or stream `node-id` to `volume`, a fraction like `AudioDevice.volume`: 1 is 100 %, and a value above 1.5 is 1.5. The channels keep their balance. A `volume` that isn't a number is ignored, and so is a `node-id` that isn't known. A newer value for a node replaces one that waits. |
| `callback set-muted(node-id: string, muted: bool)` | setter on `node-id` | Mutes or unmutes the device or stream `node-id`; the volume stays. A `node-id` that isn't known is ignored. A newer value for a node replaces one that waits. |
| `callback set-default(device-id: string)` | setter | Chooses the device `device-id` as the default of its direction, as `wpctl set-default` does; `sink` or `source` follows once PipeWire has made the change. Ignored for a stream and for a monitor. |
| `callback set-port(device-id: string, port-id: string)` | setter on `device-id` | Switches the device `device-id` to its port `port-id`, such as from the speakers to the headphones, and PipeWire's session manager remembers it, as `pavucontrol` does; `ports` follows once PipeWire has made the change. The port keeps the volume and mute it has. A device or port that isn't listed, the port in use, an unplugged port, and a device whose ports are read again are ignored. |
| `callback set-profile(card-id: string, profile-id: string)` | setter on `card-id` | Makes the profile `profile-id` the profile of the card `card-id`, and PipeWire's session manager remembers it, as `pavucontrol` does; `cards` follows once PipeWire has made the change. A card or profile `cards` doesn't list is ignored. |

## Events

A window gets an event by declaring its handler as a public callback.

| Handler | When |
|---|---|
| `audio-sink-changed(volume: float, muted: bool)` | The default output's volume or mute changed, whoever changed it (a key, a mixer, another program). Never for the first state after the service starts, for a device that appears, or when the default switches to another device. |
| `audio-source-changed(volume: float, muted: bool)` | The default input's volume or mute changed, as `audio-sink-changed` says of the output. |
| `audio-sink-mute-changed(muted: bool)` | The default output's mute changed; its volume may be the same. Sent next to `audio-sink-changed`: a volume change that leaves the mute alone calls only the `-changed` handler. |
| `audio-source-mute-changed(muted: bool)` | The default input's mute changed; its volume may be the same. Sent next to `audio-source-changed`. |

## Use

```slint
import { Audio } from "@atria/audio.slint";
```

Shown in `examples/features/audio`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 2 more.

How-to: [A mixer](../../how-to/mixer.md), [An OSD](../../how-to/osd.md).
