# KeyNavigation

A global of the `@atria` library, declared in `window.slint`.

The keyboard cursor of the window owning this copy of the globals, set by the runtime for a
window with `LayerWindow.key-navigation`; the properties stay empty (and `visible` false) for
any other window. A control draws itself as the cursor with a binding on these, not a handler:
`background: KeyNavigation.visible && KeyNavigation.at == "audio-tab" ? Palette.accent-background : Palette.background;`

The cursor rests on an element with an `accessible-id`, an accessible role and a default action
(`accessible-action-default`, which Return and Space run) or increment and decrement actions
(which Left and Right run, as a `SliderArea` has), not `accessible-enabled: false`. It starts
from the first element in reading order, and an arrow moves to the nearest element beyond the
current one's edge in its direction. While a popup is open, only its elements count.

The first arrow only places the cursor, on the element that comes first in reading order (top,
then left). After that an arrow moves it to an element beyond the current one's edge in its
direction, and with none that way it stays. Sideways, an element in line with the current one
(their extents overlap across the arrow's axis) beats any that isn't, so Right from a wide
button reaches the narrow one beside it before a wide element up and to the right. Vertically
it wins only when it is nearer, its near edge closer than the other's far edge, so Down from a
narrow header reaches the short rows beside its column before a full-width row below them.
Otherwise the nearest wins, measured from the current element's edge to the candidate's near
edge along the arrow and between the centres across it.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `at` | `in` | `string` | The `accessible-id` of the element the cursor is on; empty while it is on none. |
| `visible` | `in` | `bool` | Whether to draw the cursor: true after a navigation key moved or placed it, false again after the pointer moves over the window and when the window hides. |
| `x` | `in` | `length` | The element's left edge, in the coordinates of the window, or of the popup the element is in. |
| `y` | `in` | `length` | The element's top edge, likewise. |
| `width` | `in` | `length` | The element's width. |
| `height` | `in` | `length` | The element's height. |

## Actions

| Signature | Description |
|---|---|
| `callback reset()` | Clears the cursor as a hide does (`at` empty, `visible` false, nothing remembered), so the next navigation key places it on the first element in reading order. Call it where the window switches its content while it stays shown, such as a panel host showing another dropdown; otherwise the next arrow continues from the old content's last rectangle. |

## Use

```slint
import { KeyNavigation } from "@atria/lib.slint";
```

Shown in `examples/features/key-navigation`, `examples/cytria`.

How-to: [Keyboard navigation](../../how-to/key-navigation.md).
