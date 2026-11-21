# ClickArea

A component of the `@atria` library, declared in `input.slint`.

A TouchArea that reports clicks with any button, presses, releases, a press that lasts, and
wheel steps. Use `clicked-with`, `pressed-with`, `released-with`, `held`, `stepped` and
`clicked`, and leave `pointer-event` and `scroll-event` to it: a handler set there replaces
the one that makes these work.

```slint
import { ClickArea } from "@atria/lib.slint";
```

Inherits `TouchArea`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `hold-delay` | `in` | `duration` | `400ms` | How long a press lasts before `held` is called. |
| `hold-interval` | `in` | `duration` | `40ms` | The time between the calls of `held` after the first. Zero calls it once per press. |

## Callbacks

| Signature | Description |
|---|---|
| `callback clicked-with(button: PointerEventButton)` | A click (press and release inside) with `button`: left, right or middle. A left click calls `clicked` too. |
| `callback pressed-with(button: PointerEventButton)` | A button went down in the area (a second button pressed meanwhile is ignored): a key that acts when touched, not when lifted. |
| `callback released-with(button: PointerEventButton)` | The press ended: the button was released, wherever the pointer is, or the system cancelled a touch. Every `pressed-with` is followed by one, so a key pressed there is never left down. |
| `callback held(button: PointerEventButton)` | The press has lasted `hold-delay`, and then again every `hold-interval` while it goes on: a long press, a key that repeats. |
| `callback stepped(steps: int)` | Whole wheel notches: positive when the wheel turns away from the user (up), negative toward. Touchpad scrolling adds up until a notch's worth. |
