# PadButton

An enum of the `@atria` library, declared in `pad.slint`.

A button named by its position on a `PlayStation` controller; the guide, start, select, and
stick buttons have the same name on every controller. The left stick pushed far in a direction
counts as that D-pad button; the analog triggers of controllers without trigger buttons count as
L2 and R2.

```slint
import { PadButton } from "@atria/pad.slint";
```

## Values

- `up`: The D-pad, or the left stick.
- `down`: The D-pad, or the left stick.
- `left`: The D-pad, or the left stick.
- `right`: The D-pad, or the left stick.
- `cross`: The bottom face button: Xbox's A.
- `circle`: The right face button: Xbox's B.
- `triangle`: The top face button: Xbox's Y.
- `square`: The left face button: Xbox's X.
- `l1`: The left bumper.
- `r1`: The right bumper.
- `l2`: The left trigger.
- `r2`: The right trigger.
- `guide`: The PS button, Xbox's guide button. Holding it 0.4 s also opens the wheel.
- `start`: Options on a `PlayStation` controller, Menu on an Xbox one.
- `select`: Create on a `PlayStation` controller, View on an Xbox one.
- `l3`: Pressing the left stick in.
- `r3`: Pressing the right stick in.
