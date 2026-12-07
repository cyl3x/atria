# Pointer

A global of the `@atria` library, declared in `window.slint`.

The scroll event being dispatched, set by the runtime in each window just before a
`scroll-event` handler runs: read it inside the handler. A touchpad gesture ends with an event
of no distance and `scroll-stopped` true, which a `TouchArea` reports like any other:
`scroll-event(e) => { if Pointer.scroll-stopped { root.settle(); } accept }`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `scroll-source` | `in` | [`PointerScrollSource`](PointerScrollSource.md) | `PointerScrollSource.wheel` | What the scroll was made with. A compositor that doesn't say gives `wheel` for a notch and `continuous` for anything else. |
| `scroll-stopped` | `in` | `bool` | | Whether the event ends the gesture: the fingers lifted. A compositor says so for fingers, not for a wheel. |

## Use

```slint
import { Pointer } from "@atria/lib.slint";
```

Shown in `examples/features/pointer`, `examples/cytria`, `examples/features/sketch`.

How-to: [A drawing overlay](../../how-to/drawing-overlay.md).
