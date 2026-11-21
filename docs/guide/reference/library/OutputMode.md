# OutputMode

A struct of the `@atria` library, declared in `outputs.slint`.

One mode of an output.

```slint
import { OutputMode } from "@atria/outputs.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The mode's identifier, `<width>x<height>@<refresh in mHz>`: what `set-mode` takes. |
| `width` | `int` | Width in physical pixels. |
| `height` | `int` | Height in physical pixels. |
| `refresh` | `float` | Vertical refresh rate in Hz; 0 where the mode has no fixed rate. |
| `preferred` | `bool` | Whether the output prefers this mode. |
