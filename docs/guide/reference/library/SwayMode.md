# SwayMode

A struct of the `@atria` library, declared in `sway.slint`.

An output's mode.

```slint
import { SwayMode } from "@atria/sway.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `width` | `int` | Its width in physical pixels, before the rotation. |
| `height` | `int` | Its height in physical pixels, before the rotation. |
| `refresh` | `float` | Its refresh rate in hertz; 0 when the output doesn't say. |
