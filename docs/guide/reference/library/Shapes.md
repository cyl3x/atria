# Shapes

A global of the `@atria` library, declared in `shapes.slint`.

Functions that answer the `commands` of a `Path`, so that a config draws gauges, rings and
graphs with a `Path` of its own and keeps the stroke, fill and animation itself. Set the `Path`
to `fit: preserve`: the numbers are then its logical pixels from its top left, and the stroke is
not inset. A number that isn't one, or that is too large for the renderer, gives an empty path
or a clamped one. Always there; nothing starts when a config imports `Shapes`.

## Queries

| Signature | Description |
|---|---|
| `pure callback arc(center-x: length, center-y: length, radius: length, start: angle, sweep: angle) -> string` | An arc of a circle, for rings, gauges and pie outlines. An angle of 0 points right and a positive sweep runs clockwise (`-90deg` starts at the top). A sweep of a whole turn or more is a full circle; a zero sweep, or a radius that isn't positive, is an empty path. |
| `pure callback sparkline(values: [float], width: length, height: length, min: float, max: float) -> string` | A line through `values`, spread evenly from the left edge of `width` to its right edge, `min` on the bottom of `height` and `max` on the top. Values outside the range are clamped to it and a NaN is `min`. One value is a flat line across; no values, a `width` or `height` that isn't positive, or a `min` that isn't below `max` is an empty path. Of more than 1024 values, the last 1024 are drawn. |
| `pure callback sparkline-area(values: [float], width: length, height: length, min: float, max: float) -> string` | The line of `sparkline`, closed down to the bottom of `height`, for a fill under the graph. Empty where `sparkline` is. |

## Use

```slint
import { Shapes } from "@atria/shapes.slint";
```

Shown in `examples/features/shapes`, `examples/cytria`, `examples/noctria`.
