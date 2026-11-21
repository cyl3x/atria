# AudioDevice

A struct of the `@atria` library, declared in `audio.slint`.

A sink or source.

```slint
import { AudioDevice } from "@atria/audio.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | PipeWire's node name, such as `alsa_output.pci-0000_00_1f.3.analog-stereo`, which `Audio.set-default`, `set-volume` and `set-muted` take. When a sink is the default input (recording what plays), its monitor is an input with the sink's name and `.monitor`. |
| `direction` | [`AudioDirection`](AudioDirection.md) | Whether it is an output or an input. |
| `description` | `string` | What to show, such as `Built-in Audio Analog Stereo`. |
| `profile` | `string` | `device.profile.description`, such as `High Fidelity Playback (A2DP Sink)`; it also tells the ports of one card apart, such as `HDMI / DisplayPort 3 Output`. Empty when the device has none or while no window reads `devices`, for a device that isn't a default. |
| `default` | `bool` | Whether it is the default of its direction. |
| `unplugged` | `bool` | Whether its port is unplugged (`pactl` says "not available"); false for a device that isn't read. |
| `volume` | `float` | A fraction: 0 is silent and 1 is 100 %. A boosted device shows more than 1, up to 1.5. 0 for a device that isn't read. |
| `muted` | `bool` | Whether it is muted. |
| `kind` | [`AudioDeviceKind`](AudioDeviceKind.md) | What it is, from PipeWire's `device.form-factor` and `device.icon-name` and the direction: `headphones` for `headphone`; `headset` for `headset`, `hands-free` and `handset`; `hdmi` for `tv` or an icon naming `HDMI` or `DisplayPort`; `speaker` for an output of `internal`, `speaker`, `hifi`, `car`, `portable` or `computer`, and `microphone` for an input of those and of `microphone` and `webcam`. Without a form factor the icon decides (`headphone`, `headset`, `speaker`, `microphone` in its name); `other` for the rest, and for a device that isn't read: PipeWire tells these only of a device that is read. |
| `bus` | [`AudioBus`](AudioBus.md) | How it is connected, from `device.bus`; `other` when it says nothing or for a device that isn't read. |
| `icon-name` | `string` | PipeWire's `device.icon-name`, such as `audio-headset-bluetooth`, an icon name for `Icons.icon`; empty when PipeWire gives none or for a device that isn't read. |
| `ports` | \[[`AudioPort`](AudioPort.md)\] | The ports of its sound card that serve it, such as headphones and speakers, in PipeWire's order; the ids stay put. Empty for a device that isn't read and for a device without ports, such as a Bluetooth sink or a virtual one. |
