# ListCursor

A component of the `@atria` library, declared in `input.slint`.

A keyboard cursor over a list or a grid: the arithmetic, the empty list, wrap, columns. It
draws nothing and has no size, so it goes outside layouts, as `Appear`. Forward the keys and
reveal the row it moves to:

```slint
list-cursor := ListCursor {
    count: root.results.length;
    moved(i) => { list.ensure-row-visible(i, ScrollBehavior.instant); }
    activated(i) => { root.launch(i); }
}
field := TextInput {
    key-pressed(event) => { list-cursor.press(event) }
}
```

A field with text should not forward Left and Right: the caret needs them (they move only when
`columns` is above 1). Highlight `index`; call `point(i)` on hover and `reset()` when the query
changes or the window hides.

```slint
import { ListCursor } from "@atria/lib.slint";
```

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `count` | `in` | `int` | | How many rows there are. `index` is clamped to it, but the row the keys set is kept: a list that shrinks and grows back returns to it. |
| `columns` | `in` | `int` | `1` | Items per row. Up and Down move by it; Left and Right move by one only when it is above 1. |
| `page` | `in` | `int` | `8` | How far PageUp and PageDown move. |
| `wraps` | `in` | `bool` | | Whether a move past an end continues at the other end in reading order: in a grid Up and Down move by `columns` and wrap through the whole list (`columns` 1 wraps a list). Otherwise the cursor stops at the first or last item (a move into a last row that is short lands on its last item). PageUp and PageDown stop at the ends either way. |
| `index` | `out` | `int` | `Math.max(0, Math.min(raw, root.count - 1))` | The row the cursor is on: 0 while `count` is 0, never past the last row. |

## Callbacks

| Signature | Description |
|---|---|
| `callback moved(index: int)` | The cursor moved to `index` through `press`, `point` or `reset`. |
| `callback activated(index: int)` | Return was pressed on row `index` of a list that isn't empty. |

## Functions

| Signature | Description |
|---|---|
| `function press(event: KeyEvent) -> EventResult` | Handles a key of the field or the list: arrows, Tab, Backtab, PageUp, PageDown and Return. Returns `reject` for any other key, for a repeated Return and for a Return with a modifier, so those stay the config's. |
| `function point(index: int)` | Puts the cursor on `index` (a hover, a click), clamped to the list. |
| `function reset()` | Puts the cursor on row 0. |
