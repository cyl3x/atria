# AreaPicker

A component of the `@atria` library, declared in `input.slint`.

A region picked with the pointer, and nothing drawn: the element is a TouchArea the size of its
parent, the window, and a config draws the dim, the border and the handles from `area-*`.

```slint
picker := AreaPicker {
    picked => { Capture.save-region("shot", path, region(self.area-x, self.area-y, self.area-width, self.area-height)); }
}
if picker.has-area: Rectangle {
    x: picker.area-x; y: picker.area-y;
    width: picker.area-width; height: picker.area-height;
    border-width: 1px; border-color: white;
}
FocusScope { key-pressed(event) => { picker.press(event) } }
```

A press and drag makes an area; while one exists, eight handles (corners and sides) move its
edges and a press inside moves it. A press outside the handles starts a new area. Dragging an
edge past the opposite one flips the area. The pointer stops at the window's edges, and edges
snap to device pixels (`Screen.scale`). A click without a drag changes nothing, and a cancel
(the system took the pointer) restores the area as it was.

It works on the window's output. A selection across outputs is kept in a `State` and mirrored
into each window with `set-area`.

```slint
import { AreaPicker } from "@atria/lib.slint";
```

Inherits `TouchArea`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `has-area` | `out` | `bool` | | Whether an area exists. |
| `area-x` | `out` | `length` | | The area's left edge in the window's logical pixels; 0 while there is no area. |
| `area-y` | `out` | `length` | | The area's top edge, likewise. |
| `area-width` | `out` | `length` | | The area's width, likewise. |
| `area-height` | `out` | `length` | | The area's height, likewise. |
| `handle-reach` | `in` | `length` | `20px` | How far from a handle's point a press still takes the handle. A side's handle is at the middle of the side. |

## Callbacks

| Signature | Description |
|---|---|
| `callback released()` | A drag, a move or a handle drag ended with the area as shown. |
| `callback picked()` | Return or Space was pressed (through `press`) while an area exists. |

## Functions

| Signature | Description |
|---|---|
| `function set-area(x: length, y: length, width: length, height: length)` | Shows the box `x`, `y`, `width`, `height` (clamped to the window), as a config mirrors a selection made on another output. |
| `function clear()` | Removes the area. |
| `function press(event: KeyEvent) -> EventResult` | Handles Return and Space without repeat or modifier: `picked` when an area exists. Returns `reject` for any other key, so Escape and the rest stay the config's. |
