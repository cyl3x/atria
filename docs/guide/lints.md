# Lints

`atria check` reads a config for pitfalls that compile and run, but cost wakeups or do something other than meant. Each is a warning with file, line and column on stderr, in the compiler's shape:

```
shell.slint:12:5: warning[timer-while-hidden]: this `Timer` runs while window `Panel` is hidden, and wakes the shell each interval
  help: bind `running` to `Surface.shown`
```

Lints never fail the check by themselves. `atria check --deny-warnings` makes any warning exit 1, for a build or a CI job that needs a clean config. The running shell never runs them: the check compiles the config once more to read its tree, which is why `check` takes a moment longer. Only the config's own files are read, never the `@atria` library or `std-widgets.slint`. The reference lists every lint in one table ([lints reference](reference/lints.md)).

To silence a rule where it is meant, write a comment on the line of the finding or the line before it:

```slint
import { LayerWindow } from "@atria/lib.slint";

export component Panel inherits LayerWindow {
    namespace: "panel";
    starts-hidden: true;

    // atria: allow(timer-while-hidden)
    Timer { interval: 1s; triggered => { debug("tick"); } }
}
```

Several names go in one comma-separated list, `allow(for-long, size-animated)`. There is no switch for a whole file or config.

An allow also works on a declaration that holds the findings: on a property for `bound-assigned`, where it covers every assignment to it, and on a component for `size-animated`, where it covers every animated size inside it.

- [Demand](#demand): `activity-missing`, `activity-outside-logic`, `query-in-handler`
- [Events](#events): `event-unknown`, `event-signature`
- [Windows](#windows): `shown-while-starts-shown`, `shown-while-reads-watched`, `reveal-edge-without-edge`, `lock-transparent`
- [Cost](#cost): `timer-while-hidden`, `timer-restarted-while-stopped`, `size-animated`, `for-long`, `measure-while-hidden`, `rate-overridden`, `transform-not-drawn`, `backdrop-blur-not-drawn`
- [Bindings and lists](#bindings-and-lists): `bound-assigned`, `list-field-unknown`
- [Library elements](#library-elements): `secret-field-handler-replaced`, `click-area-handler-replaced`

## Demand

What a counting window reads, queries and places is what services work for ([concepts](concepts.md#the-five-verbs)).

### `activity-missing`

A property that is filled only while a window places an element stays empty in a config that places none. The lint names the property and the element:

```
warning[activity-missing]: `Network.has-secret-request` stays empty: no window places `NetworkSecretAgent`
  help: place `NetworkSecretAgent {}` in a `Logic` window
```

Fix: place the element where the help says: in a `Logic` window for a server or an agent, in the window that shows it for any other element. A config that runs another agent or server for that job does not place it, and silences the lint where it reads the list.

### `activity-outside-logic`

A server or an agent (the [elements for a `Logic` window](reference/library/README.md#elements-for-a-logic-window)) acts only while its window counts, and an `if` in a hidden layer window does not update. Placed in a layer window, it stops when that window hides.

```
warning[activity-outside-logic]: `NetworkSecretAgent` acts only while window `Dialog` is shown: a server or an agent belongs in a `Logic` window
  help: move `NetworkSecretAgent {}` into a window that inherits `Logic`
```

Fix: a window that inherits `Logic` holds the element; the dialog reads the requests ([`Logic` windows](concepts.md#logic-windows)).

### `query-in-handler`

A query is a pure callback whose answer arrives later. Called in a handler it returns the pending value, and the service hears nothing of it after the handler returns.

```slint
// fragment: the query in a binding
property <NetworkTraffic> traffic: Network.traffic("wlan0");
clicked => { debug(root.traffic.rx-bytes-per-second); }
```

Fix: bind the query to a property and read the property in the handler, as above.

## Events

An event is a callback of a window named `<global>-<event>` ([concepts](concepts.md#the-five-verbs)).

### `event-unknown`

A callback starts with a global's prefix (such as `power-`) and is spelled almost like one of its events, but is none of them, so no service calls it. The help names the event it is close to. A name that only starts with the prefix (`power-countdown`) is the config's own and is left alone.

```
warning[event-unknown]: `power-battery-lw` is spelled like an event of `Power` but is none of its events, so no service calls it
  help: did you mean `power-battery-low`? A callback of the config's own needs a name further from the events of `Power`
```

Fix: spell the event as the global's page does, or rename a callback of your own so that it isn't one letter off an event.

### `event-signature`

An event is declared with other argument types than the service passes, so it is not delivered.

```
warning[event-signature]: `power-battery-low` is an event of `Power`, but takes (string) where the event passes (float): the event isn't delivered to it
  help: declare it as `callback power-battery-low(level: float);`
```

Fix: declare it as the help says.

## Windows

### `shown-while-starts-shown`

The runtime follows `shown-while` only for a window that starts hidden. On a window that starts shown it does nothing.

Fix: add `starts-hidden: true;` to the window, in its own body.

### `shown-while-reads-watched`

A hidden window does not count, so its `shown-while` is not a read: a property that is watched or rate-driven (`Bluetooth.discovering`, `System.cpu`) is kept current only while a counting window reads it, and a condition built on it cannot change while the window is hidden. The lint names the property:

```
warning[shown-while-reads-watched]: `shown-while` of window `Pairing` reads `Bluetooth.discovering`, which no counting window keeps current while it is hidden: the condition cannot change
  help: read `Bluetooth.discovering` in a `Logic` window, or in a window that is shown
```

Fix: read the property in a `Logic` window (`Text { text: Bluetooth.discovering; }` is enough), or in a bar that is shown. A config where some `Logic` window already reads it is not reported.

### `reveal-edge-without-edge`

`reveal-edge` shows a hidden window when the pointer reaches the edge it is anchored to. A window anchored to none, to two opposite sides only, or to a corner has no edge, and the property does nothing.

Fix: anchor the window to one side (`bottom: true`, with `left` and `right` to stretch along it).

### `lock-transparent`

A lock window's `background` must be opaque: the compositor shows only its own colour behind a lock, so a transparent lock window shows no desktop.

Fix: an opaque `background`. The default, black, is opaque.

## Cost

### `timer-while-hidden`

A `Timer` that always runs, and an animation that never ends, keep waking the shell while a window that can hide is hidden.

```slint
// fragment: gated by the window
Timer { interval: 1s; running: Surface.shown; triggered => { /* ... */ } }
Rectangle { animate opacity { duration: 1s; iteration-count: Surface.visible ? -1 : 1; } }
```

Fix: bind `running` to `Surface.shown`, and `iteration-count` to `Surface.visible ? -1 : 1`. A window that is never hidden is not reported.

### `timer-restarted-while-stopped`

`restart()` does nothing on a timer that is not running, and the lint finds one that nothing starts.

Fix: `if t.running { t.restart(); } else { t.start(); }`.

### `size-animated`

Animating `width` or `height` of an element in a layout, or of one that holds a layout, runs the layout again on every frame and redraws what depends on the size, a shadow among it. A plain rectangle outside any layout, such as a level bar's fill, is not reported.

Fix: animate `x`, `y`, `opacity` or a scale instead.

### `for-long`

A plain `for` builds a row for every entry, shown or not. The lint reports a `for` over a list that can grow long (notification history, the application list, the clipboard history) outside a `ListView`.

Fix: show it in a `ListView`, which builds only the visible rows. A short list (workspaces, a handful of devices) stays a `for`.

### `measure-while-hidden`

An invisible element with no `x` or `y` in a parent that is not a layout holds its parent at least as large as itself, though nothing shows it. A `Text { opacity: 0; }` kept only to read its `preferred-width` is the usual case.

Fix: give it `x: 0;` if it only measures, which takes it out of the parent's size and keeps its `preferred-width`; delete it otherwise.

### `rate-overridden`

A window follows a rate-driven property at the shortest interval any of its bindings asks, and a plain read asks the property's default. An `-every(interval)` ask is reported when another read of the property in the same window, at the ask's `if` or `for` or outside it, asks a shorter one: that read exists whenever the ask does, so the ask changes nothing and the window samples faster than written.

```
warning[rate-overridden]: System.memory-every(3s) has no effect: `System.memory` at bar.slint:413 asks every 2 s in the same window, and the shortest interval wins
```

A shorter read under an `if` that the ask is not under, or in another window, does not override it. A bare read is never reported, and an interval that is not a constant is skipped.

Fix: ask the same interval everywhere, or move the faster read under the `if` that needs it.

### `transform-not-drawn`

The software renderer, the default, does not draw `transform-rotation` or `transform-scale`: the element draws untransformed. `atria check --renderer gpu` (or `ATRIA_RENDERER=gpu`) skips this lint. Otherwise the lint reports every binding of either, and of `transform-scale-x` and `transform-scale-y`. A `transform-origin` alone is not reported.

```
warning[transform-not-drawn]: `transform-scale` is not drawn by the software renderer this check assumes (`--renderer` is not `gpu`): the element draws untransformed. With `--renderer gpu` (`ATRIA_RENDERER=gpu`) it draws, and the check skips this lint
  help: animate the size, the position or the opacity instead, or draw the shape with a `Path`
```

Fix: animate `width` and `height`, `x`, `y` or `opacity`, or draw the shape with a `Path`. A config that needs the transform runs the shell and the check with `--renderer gpu` ([performance](performance.md#the-renderer)) and allows the lint where it is meant.

### `backdrop-blur-not-drawn`

The software renderer, the default, does not draw `backdrop-blur`: the rectangle draws without the blur. Only the GPU renderer does, and it blurs what the same window drew under the rectangle, never another window's content. `atria check --renderer gpu` (or `ATRIA_RENDERER=gpu`) skips this lint. Otherwise the lint reports every binding of `backdrop-blur`.

```
warning[backdrop-blur-not-drawn]: `backdrop-blur` is not drawn by the software renderer this check assumes (`--renderer` is not `gpu`): the rectangle draws without the blur. With `--renderer gpu` (`ATRIA_RENDERER=gpu`) it blurs only what its own window drew under it, and the check skips this lint
  help: draw a translucent `background` without the blur, or check with `--renderer gpu` (`ATRIA_RENDERER=gpu`) and allow the lint where the blur is meant
```

Fix: a translucent `background` alone, or `--renderer gpu` ([performance](performance.md#the-renderer)) with the lint allowed where the blur is meant.

## Bindings and lists

### `bound-assigned`

Assigning a property removes its binding, so it stops following what it depends on. The lint reports an assignment to a property whose binding depends on other properties. A property with a constant start value is fine to assign.

Fix: keep the changing value in a property of its own, or bind with `<=>`. A binding meant to hold only until the first assignment is fine: silence it. This is the trap of Slint's `Switch` and `Slider` too ([binding and assignment](slint-for-shells.md#binding-and-assignment)).

### `list-field-unknown`

A literal field name of a `Lists` condition or `field` argument that the row type does not have matches nothing. The help lists the fields. A name built at run time is not checked at check time: the running shell logs it once.

Fix: spell the field as the row's reference page does ([lists](lists.md)).

## Library elements

### `secret-field-handler-replaced`

A `SecretField` clears itself through its own `accepted` and `edited` handlers: `accepted` calls `submitted(secret)` and clears the text, `edited` calls `typed()` and restarts `clear-after`. A handler written there replaces them, and the secret stays in the field, on a lock screen too.

```
warning[secret-field-handler-replaced]: this `accepted` handler replaces the one of `SecretField`, which calls `submitted` and clears the text: the secret stays in the field
  help: handle `submitted(secret)` for Return, and `field.clear()` after sending by a button
```

Fix: use `submitted(secret)` for Return and `typed()` for an edit.

### `click-area-handler-replaced`

A `ClickArea` makes its callbacks (`clicked-with`, `pressed-with`, `released-with`, `held`, `clicked`, `stepped`) in its own `pointer-event` and `scroll-event` handlers. A handler written there replaces them, and the callbacks are never called.

```
warning[click-area-handler-replaced]: this `pointer-event` handler replaces the one of `ClickArea`, which calls `clicked-with`, `pressed-with`, `released-with`, `held` and `clicked`
  help: use `clicked-with`, `pressed-with`, `released-with` and `held`, or a `TouchArea` to handle `pointer-event` yourself
```

Fix: use the callbacks, or a `TouchArea` where the handler is the point.
