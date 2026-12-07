# Screen

A global of the `@atria` library, declared in `window.slint`.

The output the window is on, set by the runtime: for a `per-output` window, its own output; for
any other, the output its surface was last entered on (`wl_surface.enter`), which it keeps
until it enters another or the window is hidden. The compositor chooses the output of a shown
window, so before it says, and while the window is hidden, the properties are empty (0 and an
empty name) and `output-known` is false: a `shown` handler of such a window sees them empty.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `name` | `in` | `string` | Its name, such as `DP-1`; empty while `output-known` is false. |
| `scale` | `in` | `float` | Its scale: physical pixels per logical pixel, such as 1.5; 0 while `output-known` is false. |
| `x` | `in` | `length` | Its left edge in the compositor's logical pixel space, which layouts several outputs side by side; 0 where the compositor doesn't say, and while `output-known` is false. |
| `y` | `in` | `length` | Its top edge in logical pixels, likewise. |
| `width` | `in` | `length` | Its width in logical pixels (the physical width over `scale`, after the output's rotation); 0 while `output-known` is false. |
| `height` | `in` | `length` | Its height in logical pixels, likewise. |
| `output-known` | `in` | `bool` | Whether the output is known: always for a `per-output` window, once the surface enters an output for any other. |
| `focused` | `in` | `bool` | Whether the output has the focus: the compositor's backend says its workspace is the focused one. False while `output-known` is false and where no backend runs (`Compositor.available` is false). |

## Use

```slint
import { Screen } from "@atria/lib.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/noctria`, `examples/features/layer-window` and 6 more.

How-to: [A bar on every output](../../how-to/bar-per-output.md), [A reusable control](../../how-to/component.md), [A wallpaper](../../how-to/wallpaper.md).
