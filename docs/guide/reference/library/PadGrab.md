# PadGrab

A component of the `@atria` library, declared in `pad.slint`.

Takes the controllers exclusively while it exists, so that a game reading the controller's input
device doesn't get the same presses the shell reacts to. Place it where something the pad drives
is shown: it counts while its window counts, shown or a `Logic` window. Programs that read the
controller's raw HID reports, such as Steam Input or SDL's HIDAPI drivers, still get them. A
controller another program grabbed already stays with it, and a grab that fails is logged. While
the session is locked nothing is grabbed.

It acts while it exists in a counting window.

```slint
import { PadGrab } from "@atria/pad.slint";
```
