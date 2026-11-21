# Logic

A component of the `@atria` library, declared in `window.slint`.

Logic that belongs to no window: watchers that react to a service (`changed` handlers), IPC
handlers (`callback` declarations that `atria msg call` reaches), timers, idle steps. A config
exports a component that inherits it, with nothing to draw:

```slint
export component Watcher inherits Logic {
    property <bool> charging: Power.summary.state == PowerChargeState.charging;
    changed charging => { /* … */ }
}
```

The runtime creates it with the config and keeps it until the config reloads. It never maps and
no `Shell.show`, `Shell.hide`, `Shell.toggle` or IPC `show` reaches it, so no output sees it and
nothing draws; it counts, so what it reads, asks and places keeps services working for as long
as the shell runs, which is where servers and agents (`NetworkSecretAgent`) go.
`Surface.shown` is true in it, so a `Timer { running: … }` bound to it runs. An ask a binding
in it calls (`Sources.output`, `Calculator.result`) is served: the runtime settles it after
the `changed` handlers that read it, as a frame does in a window that draws. The runtime
builds its rows and settles it after every command (a keybinding, `atria msg`, a service's
update) and every frame of a window that draws, so an `if` a click toggles takes effect at
once; one that only a `Timer` in it toggles waits for the next of these. It has no placement,
no `shown()` or `hidden()` events. A `for` in it still follows service updates (the runtime
builds the rows, since no frame does), so a layout in it can count a list's rows. It costs the
creation of a window the platform never maps: some heap, and no resident memory.

```slint
import { Logic } from "@atria/lib.slint";
```

Inherits `Window`.
