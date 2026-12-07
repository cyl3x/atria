# PointerScrollSource

An enum of the `@atria` library, declared in `window.slint`.

What a scroll gesture was made with, as the compositor says.

```slint
import { PointerScrollSource } from "@atria/lib.slint";
```

## Values

- `wheel`: A wheel notch, or a tilt of the wheel.
- `finger`: Fingers on a touchpad.
- `continuous`: A continuous scroll that isn't fingers.
