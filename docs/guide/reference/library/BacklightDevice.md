# BacklightDevice

A struct of the `@atria` library, declared in `backlight.slint`.

One backlight device: a screen's or a keyboard's.

```slint
import { BacklightDevice } from "@atria/backlight.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The kernel's name for it, such as `intel_backlight` or `tpacpi::kbd_backlight`, which `Backlight.set-brightness` takes. |
| `brightness` | `float` | Its brightness, 0 to 1. |
| `steps` | `int` | How many hardware steps its scale has, at least 1: one step is `1 / steps`. |
