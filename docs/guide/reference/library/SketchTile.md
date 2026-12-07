# SketchTile

A struct of the `@atria` library, declared in `sketch.slint`.

One tile of the drawing, in the asking output's logical pixels.

```slint
import { SketchTile } from "@atria/sketch.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `x` | `length` | Left edge, relative to the output. |
| `y` | `length` | Top edge, relative to the output. |
| `width` | `length` | Width in logical pixels. |
| `height` | `length` | Height in logical pixels. |
| `image` | `image` | The pixels, at the asking window's scale. |
