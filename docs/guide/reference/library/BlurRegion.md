# BlurRegion

A struct of the `@atria` library, declared in `window.slint`.

A rounded rectangle of a window whose background the compositor blurs, relative to its top left
corner.

```slint
import { BlurRegion } from "@atria/lib.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `x` | `length` | The distance from the window's left edge. |
| `y` | `length` | The distance from the window's top edge. |
| `width` | `length` | The rectangle's width. |
| `height` | `length` | The rectangle's height. |
| `radius` | `length` | The radius of its corners; at most half the shorter side, and 256px. |
