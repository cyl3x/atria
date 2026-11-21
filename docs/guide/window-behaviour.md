# Windows in detail

The runtime's rules for a window: which one counts, which show or hide wins, and the order of `shown` and `hidden`. What each property means is in the reference: [`LayerWindow`](reference/library/LayerWindow.md), [`NormalWindow`](reference/library/NormalWindow.md) and [`Surface`](reference/library/Surface.md). The kinds and a first window are in [concepts](concepts.md#windows); each job has a [how-to](how-to/README.md).

- **When a property is read.** The properties that say what a window is (`per-output`, `starts-hidden`, `linger`, `hide-after`, `group`, `escape-hides`, `key-navigation`) are read once, when the window is created and after `settings.toml` is applied, so a binding to a setting takes the file's value. Layer, anchors, margins, exclusive zone, keyboard focus and `output` of a window that is not per output may be bound to anything, and a shown window moves when they change. Settings change only on a reload, which creates every window anew.
- **`init` may call** a service's or `Shell`'s callbacks.

## Hidden windows

A window that starts hidden is created at startup, so it opens as fast as any other.

- **It does not count.** What a hidden window reads, queries and places does not make a service work ([counting windows](concepts.md#counting-windows)). A hidden panel costs no scan or polling. Something that must work while every layer window is hidden goes in a `Logic` window.
- **Its values are up to date.** Its copy of a service global is linked to the one value every window shows, so `Audio.sink.volume` is current when the window is shown, when an IPC handler runs in it and when a `changed` handler runs in it. The rows of a `for` in it are built when it is drawn, so a hidden window keeps the rows it had until it is shown.
- **Its `changed` handlers and bindings run** whenever a value they read changes, hidden or not. Guard a handler that only matters on screen with `Surface.shown`, and bind `running: Surface.shown` on a `Timer` that is only for show ([`timer-while-hidden`](lints.md#timer-while-hidden)).
- **It gives its GPU state back.** A hidden window keeps its tree and nothing on the GPU; the first frame of a show builds the state again ([decision 0038](../decisions/0038-hidden-window-releases-gpu.md)).
- **`State` and `Saved` are one value in every window,** hidden or not. What a show only has to tell the window (the tab to open, the text to start from) goes with the show as its argument ([a window that opens on a tab](how-to/window-argument.md)).
- **It is shown by** `Shell.show` or `Shell.show-with` from another window, `atria msg show`, an IPC handler, `shown-while`, an event handler with `hide-after`, or a pointer at the window's `reveal-edge`.

`atria msg stats` lists a window that starts hidden under "Windows on request".

## A call or an action holds a hidden window

A call or an action keeps a hidden window counting until its work is done ([counting windows](concepts.md#counting-windows), [decision 0041](../decisions/0041-a-call-or-an-action-counts-its-window.md)).

- **A call** to a hidden window counts all its reads until its handler is done, so the handler finds what it reads current. Its queries are left to the window once it shows, so a handler that reads a query-backed property gets the value the window last had. A call may wait up to 200 ms for a service to deliver.
- **An action** keeps its window counting until its service is quiet, so a window may hide right after it, for 30 s at most.
- **On a timeout** the work runs with what the service has, and the log names it.

## Showing a window while something holds

`shown-while` follows a condition ([a window that shows itself](how-to/dialog.md)).

- **The window starts hidden.** `shown-while` without `starts-hidden: true` does nothing, which `atria check` warns about as [`shown-while-starts-shown`](lints.md#shown-while-starts-shown). The window is shown at once if the condition holds when it is created.
- **A hidden window's condition is not a read.** A watched or rate-driven property (`Bluetooth.discovering`, `System.cpu`) is kept current only while a counting window reads it, so a `shown-while` on it cannot change while the window is hidden. Read the property in a `Logic` window or a shown bar; `atria check` warns when no `Logic` window does ([`shown-while-reads-watched`](lints.md#shown-while-reads-watched)).
- **Only the changes count.** The window is shown when the condition turns true, as `Shell.show` shows it, and hidden when it turns false, as `Shell.hide` hides it, so `linger` and an exit animation on `Surface.visible` play. `Shell.show`, `Shell.hide`, `Shell.toggle` and `atria msg` keep working in between, and the last one wins: a dialog that hides itself on Escape stays hidden until the condition turns false and true again.
- **A `per-output` window** follows it per output: each output's window is shown while its own condition holds (`shown-while: Screen.name == State.active-output;`).

## Showing a window on an event

An OSD shows the volume or the brightness for a moment after it changes ([an OSD](how-to/osd.md)). The service sends an event, the window declares its handler, and `hide-after` hides the window again, so the window keeps no timer and no copy of the value.

- **The events** are handlers named `<global>-<event>`, which the window declares as public callbacks. [The events page](reference/library/events.md) lists them.
- **What counts as a change** is decided in the service: the same device before and after, and a value that differs. Never the first state after the service starts or restarts, a device that appears, or a switch of the default device to another one. Whoever changed the value counts: keys, a mixer, another program.
- **Where the handler runs.** In the window on the output with the focus, after the state that shows the change; of a per-output window, one instance. An event that answers a call a window made (`tray-menu-requested` answers `Tray.activate`) runs in the window that last called an action of the global.
- **`hide-after`** hides the window that long after its last show, as `Shell.hide` does (`linger` plays). Every show starts the countdown again: `Shell.show`, a toggle that shows, `atria msg show`, `shown-while` turning true, and a show while the window lingers. Any other hide ends the countdown.
- **A low-battery warning** is the same pattern with an element: `PowerBatteryAlert { levels: [0.2, 0.1]; }` in a `Logic` window makes the service send `power-battery-low(level)` at those charges, given as fractions. The handler runs once when the battery is discharging and its charge falls below a level, with the lowest level it fell below, also when the battery is already below one at the first reading.

## Window lifecycle: `shown`, `hidden` and Escape

A window that starts a visit clean and drops what it left declares `shown` and `hidden` callbacks ([a window that cleans up after itself](how-to/window-lifecycle.md)).

- **`shown`** runs when the runtime shows the window, before its first frame, once `Surface.shown` is true and before `Surface.visible` is. **`hidden`** runs when the window is unmapped: after its `linger`, after the surface is gone, before any later show. They alternate, `shown` first, however fast a hide and a show follow each other.
- **Neither runs** for a show while the window lingers (the hide is cancelled, nothing was unmapped), nor for an output that powers off and on under a shown window. While a window lingers, `Surface.shown` is true and `hidden` has not run.
- **A reload runs both:** it replaces each window, so the old one runs `hidden` and the new one runs `shown` if it shows. What a service keeps across the reload (a request, a lease) must not end in `hidden`: end it on the user's action.
- **Every way of ending is one event:** `Shell.hide`, a toggle, `atria msg hide`, `hide-after`, `shown-while` turning false, Escape, the compositor closing a `NormalWindow`. A hide by IPC fails the call the window deferred, once `hidden` calls `Ipc.fail`.
- **They are events of the window, not IPC handlers:** `atria msg call` does not list them. Declare them in the exported component that inherits the window kind: a base component's callbacks are not on the instance, so ones declared in a shared base are never called.
- **A drag holds the window.** While a `DragArea` of the window has a drag under way (from the press until the target says it is done, at most ten seconds after the drop), a hide waits: `Shell.hide`, a toggle, `atria msg hide`, `hide-after`, `shown-while` turning false, a group mate's show and Escape. The last request wins, so a show in between keeps the window, and the hide happens once, after the drag. A reload ends the drag as a cancel.
- **`escape-hides`** hides the window, as `Shell.hide` does, when an Escape reaches it and no element accepts it: a `TextInput` passes the key on, and a `FocusScope` that returns `accept` for it keeps the window. A popup of the window closes on its own Escape first. `NormalWindow` has it too; `LockWindow` never does.

## Arguments, groups and windows without a surface

- **An argument for a show:** `Shell.show-with("panel", "network")` (`atria msg show panel network`) shows the window and sets `Surface.argument` to the text before the window's `shown()` and its first frame. A show to a window that is shown already changes it in place. A show without an argument sets it empty, and a hide leaves it ([a window that opens on a tab](how-to/window-argument.md)).
- **A group:** showing a window hides the other shown windows with the same `group`, as `Shell.hide` does.
- **A window without a surface:** `export component Watchers inherits Logic { … }` is created with the config, never mapped and never reached by `Shell.show`. It holds `changed` handlers, IPC handlers, timers, and the servers and agents placed in it; it always counts ([`Logic` windows](concepts.md#logic-windows), [logic without a window](how-to/logic-without-a-window.md)).

## Animating a window in and out

`linger` is the length of the exit animation, and what animates binds to `Surface.visible` ([a window that fades](how-to/fade-window.md)).

- **`Surface.visible`** is false until one frame after the window is shown, so the first frame draws the hidden state and the change animates: the entrance plays every time, also the first. It turns false the moment the window is asked to hide.
- **The window lingers:** it stays mapped for `linger` after that, so the exit plays, then it is unmapped as any hidden window. `Surface.shown` stays true meanwhile, so a lingering window still counts.
- **It lets go of input at once:** while it lingers the window takes no keyboard and no clicks. Keys go where they would after the hide, and clicks reach what is under it, so an exclusive-keyboard menu does not swallow keystrokes for its fade-out.
- **Showing it again during the linger** cancels the unmap and takes keyboard and clicks back: the animation turns around from where it is, and nothing is mapped anew.
- **Set `linger` to at least the animation's length** (`duration: root.linger` does that): a shorter one cuts the exit off, and a `linger` of `0ms` has no exit at all.
- **An output that goes away, or a compositor that closes the surface,** ends a window at once, linger or not.

[`Appear`](reference/library/Appear.md) is the same for an element inside a shown window.
