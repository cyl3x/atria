# PadKeysToShell

A component of the `@atria` library, declared in `pad.slint`.

Sends the D-pad, cross, and circle to the shell as `pad-key-pressed` while it exists, instead of
to the focused application as arrow keys, Enter, and Escape. Place it where something the pad
drives is shown (a wheel, a panel, a menu, an on-screen keyboard): it counts only while that
window is shown. It matters only while a `PadPointer` is placed.

It acts while it exists in a counting window.

```slint
import { PadKeysToShell } from "@atria/pad.slint";
```
