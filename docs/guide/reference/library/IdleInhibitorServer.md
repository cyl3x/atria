# IdleInhibitorServer

A component of the `@atria` library, declared in `idle.slint`.

Serves `org.freedesktop.ScreenSaver` while it exists, so that browsers and players that call
`Inhibit` keep the session from idling. Without it no program can inhibit through the shell, and
`serving` is false.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { IdleInhibitorServer } from "@atria/idle.slint";
```
