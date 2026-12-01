# SliderArea

A component of the `@atria` library, declared in `input.slint`.

Turns presses, drags, the wheel and accessible increments into a value from 0 to `maximum`
(1 by default), without drawing anything and without assigning its own `value`, so `value` can
stay bound to a service. What it contains is drawn beneath its input. Set `accessible-label` on it. It takes no keyboard
focus: keys stay the config's.

It is a Rectangle around a TouchArea and not a TouchArea itself, because a TouchArea's own
`moved` callback has no parameter and this one carries the value.

```slint
import { SliderArea } from "@atria/lib.slint";
```

Inherits `Rectangle`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `value` | `in` | `float` | | The value to show, bound to the service. Never assigned inside. |
| `enabled` | `in` | `bool` | `true` | Whether it answers the pointer, the wheel and the accessible increment and decrement. False for a meter or a player that can't seek: it asks for nothing, and key navigation skips it (`accessible-enabled` follows). What it draws is the config's, as always. |
| `step` | `in` | `float` | `0.05` | One wheel notch or one accessible increment. |
| `maximum` | `in` | `float` | `1` | The top of the slider's range, 0 to `maximum`: a press at the far end asks for it. 1.5 suits a volume that can go to 150 %. A `value` above it, set elsewhere, steps down by one `step` instead of jumping to `maximum`; stepping up never passes the larger of the two. |
| `orientation` | `in` | `Orientation` | `Orientation.horizontal` | The direction the value grows in: left to right, or bottom to top. |
| `mouse-cursor` | `in` | `MouseCursor` | `MouseCursor.default` | The cursor over the slider. |
| `shown-value` | `out` | `float` | `touch.pressed ? dragged : value` | What to draw: the pointer's value while dragging, `value` otherwise, so a drawing doesn't lag behind the service's answer. |
| `has-hover` | `out` | `bool` | `touch.has-hover` | Whether the pointer is over the slider. |
| `pressed` | `out` | `bool` | `touch.pressed` | Whether the left button is held on the slider. |

## Callbacks

| Signature | Description |
|---|---|
| `callback moved(value: float)` | The value the person asked for, in 0 to `maximum`. The bound property changes only when the config handles this and the service answers. |
