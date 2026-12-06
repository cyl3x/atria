# SketchProperty

An enum of the `@atria` library, declared in `sketch.slint`.

A property of what is drawn that a scroll or a key changes.

```slint
import { SketchProperty } from "@atria/sketch.slint";
```

## Values

- `size`: The stroke width, or the eraser's diameter, in logical pixels.
- `opacity`: How opaque the colour is, 0 to 1.
- `roundness`: How round the corners and ends are, 0 to 1.
- `fill`: Whether a shape is filled: 1 or 0.
- `background`: Whether a text has a background: 1 or 0.
