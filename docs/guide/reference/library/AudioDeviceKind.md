# AudioDeviceKind

An enum of the `@atria` library, declared in `audio.slint`.

What a sink or source is, from its form factor and icon (`kind.rs` has the mapping).

```slint
import { AudioDeviceKind } from "@atria/audio.slint";
```

## Values

- `speaker`: Speakers, built in or not: an output of form factor `internal`, `speaker`, `hifi`, `car`, `portable` or `computer`.
- `headphones`: Headphones: form factor `headphone`.
- `headset`: Headphones with a microphone, input and output of one device: form factor `headset`, `hands-free` or `handset`.
- `hdmi`: An `HDMI` or `DisplayPort` output: form factor `tv`, or an icon that names one.
- `microphone`: A microphone: an input of form factor `microphone` or `webcam`, or of `internal`, `speaker`, `hifi`, `car`, `portable` or `computer`.
- `other`: Anything else, and what has no form factor or icon to tell.
