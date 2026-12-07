# Sketch

A global of the `@atria` library, declared in `sketch.slint`.

Annotations drawn over the desktop or on a board.

The drawing is one document for every window and output. Points and rectangles are in the
layout's coordinates; only the tiles are relative to an output. Nothing runs and nothing is held
while no window asks for tiles, and the document stays.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `tool` | `in` | [`SketchTool`](SketchTool.md) | The tool the pointer draws with. |
| `color` | `in` | `color` | The colour of the current target: the tool's colour, with its opacity as the alpha. |
| `size` | `in` | `length` | The tool's size. |
| `opacity` | `in` | `float` | The tool's opacity, 0.05 to 1. |
| `roundness` | `in` | `float` | The tool's roundness, 0 to 1. |
| `filled` | `in` | `bool` | Whether the tool fills its shapes. |
| `fills` | `in` | [`SketchFills`](SketchFills.md) | Whether each shape tool fills its shapes. |
| `canvas` | `in` | [`SketchCanvas`](SketchCanvas.md) | The document that is drawn and edited. |
| `annotated` | `in` | `bool` | Whether the desktop document has any annotation. |
| `cursor` | `in` | `MouseCursor` | The pointer's cursor over the drawing. |
| `brush` | `in` | [`SketchBrush`](SketchBrush.md) | What to draw at the pointer in place of the system cursor. |
| `modifiers` | `in` | `KeyboardModifiers` | The modifiers last given to `set-modifiers`, pointer or scroll events. |
| `active` | `in` | `bool` | Whether the drawing session is active. |
| `selection` | `in` | [`SketchSelection`](SketchSelection.md) | The selection: drawn by the config. |
| `editing-text` | `in` | `bool` | Whether a text is being typed; the keys go to `key-event`. |
| `caret` | `in` | [`SketchRect`](SketchRect.md) | The caret of the text being typed, 2 pixels wide and centred in its line; empty while a range is selected. |
| `text-highlight` | `in` | \[[`SketchRect`](SketchRect.md)\] | The selected range of the text being typed: a rectangle per line. |

## Queries

| Signature | Description |
|---|---|
| `pure callback tiles(x: length, y: length, width: length, height: length) -> [SketchTile]` | The tiles of the drawing that fall on an output.<br><br>A grid anchored at the output's origin, 240 logical pixels a side; only tiles with something in them are listed, left to right in rows from the top. An output off the layout, or with a size that is not a size, has none.<br><br>The answer arrives later: until it does, this returns an empty list. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback pointer-event(kind: PointerEventKind, button: PointerEventButton, x: length, y: length, modifiers: KeyboardModifiers)` | command | A pointer event at a point of the calling window.<br><br>The point is in the layout's coordinates, which the runtime computes from the window's own. |
| `callback scroll-event(delta: length, source: PointerScrollSource, stopped: bool, modifiers: KeyboardModifiers)` | command | A scroll event: steps the property the modifiers name (none: the size, control: the opacity, shift: the roundness) of the tool. A wheel notch is a step, a finger's slide steps every ten pixels, and a quick wheel steps more. The scroll stops at the default and at each stop until it pauses, reverses, changes its modifiers or ends. |
| `callback key-event(text: string, modifiers: KeyboardModifiers)` | command | A key pressed while a text is typed, which `editing-text` says. The caret moves with the arrow keys, Home and End (Control: by word, to the ends of the text), Shift extends the selection, Backspace and Delete remove a character or the selection (Control with Backspace: a word), Control+A selects all, Shift+Enter inserts a line, Enter ends the text and Escape drops it. Any other key without Control or Alt types its text. |
| `callback set-modifiers(modifiers: KeyboardModifiers)` | setter | Sets the modifiers a shape or a stroke in progress uses, without a pointer event: Shift and Alt pressed during a drag change the shape at once. |
| `callback undo()` | command | Takes back the last step of the shown document, dropping a stroke in progress. |
| `callback redo()` | command | Does again the step that was taken back. |
| `callback cancel()` | command | Drops the stroke, shape or drag in progress; with none, clears the selection; with none, `sketch-nothing-to-cancel` is sent to the window. |
| `callback toggle-eraser()` | command | The eraser, or back to the tool before it. |
| `callback set-filled(filled: bool)` | setter | Fills the shapes of the current tool, or not; a tool that has no fill ignores it. |
| `callback set-tool(tool: SketchTool)` | setter | Sets the tool. A stroke in progress is dropped, and the selection is cleared. |
| `callback set-color(color: color)` | setter | Sets the colour of every tool, and the current tool's opacity to the colour's alpha. |
| `callback set-canvas(canvas: SketchCanvas)` | setter | Shows and edits another document. A stroke in progress is dropped. |
| `callback set-active(active: bool)` | setter | Starts or ends the drawing session: an end drops what is in progress, and a start returns to the default tool unless the options remember the last one. |
| `callback select-all()` | command | Selects every annotation of the shown document and switches to the select tool; with none, nothing changes. |
| `callback delete-selection()` | command | Removes the selected annotations, as one step that undo takes back. |
| `callback clear(canvas: SketchCanvas)` | command | Removes everything on a document, as one step that undo takes back. |

## Events

A window gets an event by declaring its handler as a public callback.

| Handler | When |
|---|---|
| `sketch-adjusted(property: SketchProperty, value: float, default: bool)` | A property changed by a scroll or a fill, for the feedback label. It reaches the window that acted. |
| `sketch-nothing-to-cancel()` | An escape with no stroke or shape to drop: the config ends the session. It reaches the window that acted. |

## Use

```slint
import { Sketch } from "@atria/sketch.slint";
```

Shown in `examples/features/sketch`, `examples/cytria`.

How-to: [A drawing overlay](../../how-to/drawing-overlay.md).
