# SketchBrush

A struct of the `@atria` library, declared in `sketch.slint`.

What the config draws at the pointer while the tool hides the system cursor.

```slint
import { SketchBrush } from "@atria/sketch.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `kind` | [`SketchBrushKind`](SketchBrushKind.md) | What to draw; `none` when the system cursor shows. |
| `size` | `length` | The diameter or side. |
| `roundness` | `float` | How round a pen's nib is, 0 to 1. |
| `color` | `color` | The drawing colour, with the opacity as its alpha. |
