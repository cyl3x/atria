# SketchSelection

A struct of the `@atria` library, declared in `sketch.slint`.

What to draw of the selection, in the layout's coordinates.

```slint
import { SketchSelection } from "@atria/sketch.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `visible` | `bool` | Whether to draw it: something is selected and no handle is being dragged. |
| `x` | `length` | Left edge of the rectangle around the selected elements, 4 pixels off their bounds. |
| `y` | `length` | Top edge. |
| `width` | `length` | Width. |
| `height` | `length` | Height. |
| `outlined` | `bool` | Whether the rectangle is drawn: a line, an arrow and a triangle have dots instead. |
| `handles` | \[[`SketchPoint`](SketchPoint.md)\] | The dots of the handles to drag, for the one selected element that has them. |
