# AudioBus

An enum of the `@atria` library, declared in `audio.slint`.

How a sink or source is connected, from `device.bus`.

```slint
import { AudioBus } from "@atria/audio.slint";
```

## Values

- `internal`: The machine's own: `isa`, `platform` or `i2c`.
- `usb`: `usb`.
- `bluetooth`: `bluetooth`.
- `pci`: `pci`: a sound card, or the graphics card's HDMI audio.
- `other`: Any other bus, and a device that names none.
