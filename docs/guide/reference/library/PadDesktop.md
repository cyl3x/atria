# PadDesktop

An enum of the `@atria` library, declared in `pad.slint`.

Desktop mode's state.

```slint
import { PadDesktop } from "@atria/pad.slint";
```

## Values

- `off`: No `PadPointer` is placed.
- `on`: The virtual pointer and keyboard exist: the left stick points, the right one scrolls, R2 and L2 click, and the D-pad, cross, and circle are keys for the focused application while no counting window places `PadKeysToShell`.
- `failed`: A `PadPointer` is placed, but the virtual devices couldn't be made or were lost, usually because the compositor lacks the protocols; `desktop-failure` says why. Placing the element again tries again.
