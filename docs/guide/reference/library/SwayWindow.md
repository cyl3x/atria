# SwayWindow

A struct of the `@atria` library, declared in `sway.slint`.

A window of the scratchpad.

```slint
import { SwayWindow } from "@atria/sway.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `int` | sway's container id, which a `[con_id=…]` criterion takes. Stable while the window exists. |
| `app-id` | `string` | The app id, or the X11 class; empty when it has neither. |
| `title` | `string` | Its title; empty when it has none. |
| `workspace-id` | `string` | The id of its workspace; empty while it is hidden in the scratchpad. |
| `output` | `string` | The id of its workspace's output; empty while it is hidden in the scratchpad. |
| `focused` | `bool` | Whether it has the seat's focus. |
| `urgent` | `bool` | Whether it asks for attention. |
| `floating` | `bool` | Whether it floats. |
| `fullscreen` | `bool` | Whether it is fullscreen itself. |
| `group` | `int` | Its tab group: the id of the outermost tabbed or stacked container around it, or its own id. The windows of one tab group share it. |
| `x` | `length` | The left edge of its box in logical pixels, relative to its workspace's origin; 0 while it is hidden in the scratchpad. |
| `y` | `length` | The top edge of its box, as `x`. |
| `width` | `length` | The width of its box in logical pixels. |
| `height` | `length` | The height of its box in logical pixels. |
| `visible` | `bool` | Whether it is drawn on its workspace: not behind the front tab of a tabbed or stacked container, not hidden by a fullscreen window, and not in the scratchpad. |
| `z` | `int` | Its place in its workspace's stacking order, 0 at the bottom: the tiled windows in tree order, then the floating ones as sway stacks them. |
| `scratchpad` | [`SwayScratchpad`](SwayScratchpad.md) | Its relation to the scratchpad. |
