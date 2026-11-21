# PadPointer

A component of the `@atria` library, declared in `pad.slint`.

Desktop mode while it exists: a virtual pointer and keyboard the controllers drive. The left
stick points, the right one scrolls, R2 and L2 click, and the D-pad, cross, and circle are keys
for the focused application unless a counting window places `PadKeysToShell`. `Pad.desktop`
shows whether the devices exist. It ends while the session is locked and returns with the
unlock.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { PadPointer } from "@atria/pad.slint";
```
