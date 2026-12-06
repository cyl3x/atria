# Lints

`atria check` reads a config for pitfalls that compile and run, but cost wakeups or do something other than meant. Each is a warning with file, line and column on stderr, in the compiler's shape:

```text
warning[timer-while-hidden]: a `Timer` runs while window `Hidden` is hidden
 --> shell.slint:9:5
  |
9 |     Timer { interval: 1s; }
  |     ^^^^^ wakes the shell each interval
  |
  = help: bind `running` to `Surface.shown`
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

`atria check` reports an allow that silences nothing, or names no rule, as `allow-unused`.

- [Demand](#demand): `activity-missing`, `activity-outside-logic`, `query-in-handler`, `action-argument-refused`
- [Events](#events): `event-unknown`, `event-signature`
- [Windows](#windows): `shown-while-starts-shown`, `shown-while-reads-watched`, `reveal-edge-without-edge`, `lock-transparent`
- [Cost](#cost): `timer-while-hidden`, `timer-restarted-while-stopped`, `size-animated`, `for-long`, `measure-while-hidden`, `rate-overridden`, `transform-not-drawn`, `backdrop-blur-not-drawn`, `call-per-frame`, `text-transform-uncached`
- [Bindings and lists](#bindings-and-lists): `bound-assigned`, `list-field-unknown`, `list-pattern-invalid`, `allow-unused`
- [Library elements](#library-elements): `secret-field-handler-replaced`, `click-area-handler-replaced`
- [Input](#input): `focus-scope-over-areas`

## Demand

What a counting window reads, queries and places is what services work for ([concepts](concepts.md#the-five-verbs)).

### `activity-missing`

A property that is filled only while a window places an element stays empty in a config that places none. The lint names the property and the element:

```text
warning[activity-missing]: `Network.has-secret-request` stays empty without a `NetworkSecretAgent`
  --> shell.slint:10:18
   |
10 |     shown-while: Network.has-secret-request;
   |                  ^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: place `NetworkSecretAgent {}` in a `Logic` window
```

Fix: place the element where the help says: in a `Logic` window for a server or an agent, in the window that shows it for any other element. A config that runs another agent or server for that job does not place it, and silences the lint where it reads the list.

### `activity-outside-logic`

A server or an agent (the [elements for a `Logic` window](reference/library/README.md#elements-for-a-logic-window)) acts only while its window counts, and an `if` in a hidden layer window does not update. Placed in a layer window, it stops when that window hides.

```text
warning[activity-outside-logic]: `NetworkSecretAgent` acts only while window `Dialog` is shown
  --> shell.slint:12:5
   |
12 |     NetworkSecretAgent { }
   |     ^^^^^^^^^^^^^^^^^^
   |
   = help: move `NetworkSecretAgent {}` into a window that inherits `Logic`
```

Fix: a window that inherits `Logic` holds the element; the dialog reads the requests ([`Logic` windows](concepts.md#logic-windows)).

### `query-in-handler`

A query is a pure callback whose answer arrives later. Called in a handler it returns the pending value, and the service hears nothing of it after the handler returns.

```text
warning[query-in-handler]: `Network.traffic` is a query called in a handler
  --> shell.slint:15:34
   |
15 |             root.shown = Network.traffic("wlan0").rx-bytes-per-second;
   |                                  ^^^^^^^
   |
   = note: a query answers later: in a handler it gives the pending value, and the service stops hearing of it when the handler returns
   = help: bind `Network.traffic(…)` to a property and read the property in the handler
```

```slint
// fragment: the query in a binding
property <NetworkTraffic> traffic: Network.traffic("wlan0");
clicked => { debug(root.traffic.rx-bytes-per-second); }
```

A property bound to a query, directly or through other properties, runs when something reads it. When only handlers read it, the first handler gets the pending value, and the lint reports the property. A read in a binding, a condition, through `<=>`, or a `changed` handler on the property keeps it evaluated; a public property is not reported.

```text
warning[query-in-handler]: `busy` follows a query and only handlers read it
  --> shell.slint:30:27
   |
30 |     property <bool> busy: root.traffic.rx-bytes-per-second > 0;
   |                           ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = note: a binding runs when something reads it, so the first handler gets the query's pending value
   = help: show `busy` in the window as well, or handle `changed busy`
```

Fix: bind the query to a property and read the property in the handler, as above.

### `action-argument-refused`

An action called with literals that its definition refuses does nothing: the running shell logs it once. A literal can have the argument's type and still be one the action doesn't take, such as a negative id. A call with an argument known only at run time is not checked.

```text
warning[action-argument-refused]: `Notifications.dismiss` refuses these arguments
  --> shell.slint:13:27
   |
13 |             Notifications.dismiss(-1);
   |                           ^^^^^^^ `dismiss` argument 1 (`notification-id`) is a number, not a valid `int`
   |
   = help: pass what `Notifications.dismiss` takes; its page in the library reference lists it
```

Fix: pass a value the action takes, as its page in the library reference lists it.

## Events

An event is a callback of a window named `<global>-<event>` ([concepts](concepts.md#the-five-verbs)).

### `event-unknown`

A callback starts with a global's prefix (such as `power-`) and is spelled almost like one of its events, but is none of them, so no service calls it. The help names the event it is close to. A name that only starts with the prefix (`power-countdown`) is the config's own and is left alone.

```text
warning[event-unknown]: `power-battery-lw` is not an event of `Power`
 --> shell.slint:8:5
  |
8 |     callback power-battery-lw(level: float);
  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
  |
  = help: spell it `power-battery-low`, or name a callback of the config's own further from `Power`'s events
```

Fix: spell the event as the global's page does, or rename a callback of your own so that it isn't one letter off an event.

### `event-signature`

An event is declared with other argument types than the service passes, so it is not delivered.

```text
warning[event-signature]: `power-battery-low` takes (string) where `Power` passes (float)
 --> shell.slint:7:5
  |
7 |     callback power-battery-low(level: string);
  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
  |
  = note: `Power` never delivers the event to it
  = help: declare it as `callback power-battery-low(level: float);`
```

Fix: declare it as the help says.

## Windows

### `shown-while-starts-shown`

The runtime follows `shown-while` only for a window that starts hidden. On a window that starts shown it does nothing.

```text
warning[shown-while-starts-shown]: `shown-while` does nothing on window `Inherits`, which starts shown
  --> shell.slint:18:18
   |
18 |     shown-while: Flag.on;
   |                  ^^^^^^^^
   |
   = note: the runtime follows `shown-while` only for a window that starts hidden
   = help: add `starts-hidden: true;` to the window
```

Fix: add `starts-hidden: true;` to the window, in its own body.

### `shown-while-reads-watched`

A hidden window does not count, so its `shown-while` is not a read: a property that is watched or rate-driven (`Bluetooth.discovering`, `System.cpu`) is kept current only while a counting window reads it, and a condition built on it cannot change while the window is hidden. The lint names the property:

```text
warning[shown-while-reads-watched]: `shown-while` of window `Unfollowed` cannot change
  --> shell.slint:21:18
   |
21 |     shown-while: Bluetooth.discovering;
   |                  ^^^^^^^^^^^^^^^^^^^^^^
   |
   = note: no counting window keeps `Bluetooth.discovering` current while `Unfollowed` is hidden
   = help: read `Bluetooth.discovering` in a `Logic` window, or in a window that is shown
```

Fix: read the property in a `Logic` window (`Text { text: Bluetooth.discovering; }` is enough), or in a bar that is shown. A config where some `Logic` window already reads it is not reported.

### `reveal-edge-without-edge`

`reveal-edge` shows a hidden window when the pointer reaches the edge it is anchored to. A window anchored to none, to two opposite sides only, or to a corner has no edge, and the property does nothing.

```text
warning[reveal-edge-without-edge]: `reveal-edge` does nothing on window `Corner`
  --> shell.slint:22:18
   |
22 |     reveal-edge: 2px;
   |                  ^^^^
   |
   = note: its anchors give it no edge
   = help: anchor the window to one side, such as `bottom: true` with `left` and `right` to stretch along it
```

Fix: anchor the window to one side (`bottom: true`, with `left` and `right` to stretch along it).

### `lock-transparent`

A lock window's `background` must be opaque: the compositor shows only its own colour behind a lock, so a transparent lock window shows no desktop.

```text
warning[lock-transparent]: the `background` of lock window `Faded` is not opaque
  --> shell.slint:13:17
   |
13 |     background: #20202080;
   |                 ^^^^^^^^^^
   |
   = note: the compositor shows only its own colour behind a lock
   = help: use an opaque `background`
```

Fix: an opaque `background`. The default, black, is opaque.

## Cost

### `timer-while-hidden`

A `Timer` that always runs, and an animation that never ends, keep waking the shell while a window that can hide is hidden.

```text
warning[timer-while-hidden]: a `Timer` runs while window `Hidden` is hidden
 --> shell.slint:9:5
  |
9 |     Timer { interval: 1s; }
  |     ^^^^^ wakes the shell each interval
  |
  = help: bind `running` to `Surface.shown`
```

```slint
// fragment: gated by the window
Timer { interval: 1s; running: Surface.shown; triggered => { /* ... */ } }
Rectangle { animate opacity { duration: 1s; iteration-count: Surface.visible ? -1 : 1; } }
```

Fix: bind `running` to `Surface.shown`, and `iteration-count` to `Surface.visible ? -1 : 1`. A window that is never hidden is not reported.

### `timer-restarted-while-stopped`

`restart()` does nothing on a timer that is not running, and the lint finds one that nothing starts.

```text
warning[timer-restarted-while-stopped]: `restart()` is called on a timer that nothing starts
  --> shell.slint:40:19
   |
40 |             never.restart();
   |                   ^^^^^^^
   |
   = note: `restart()` does nothing on a timer that isn't running
   = help: call `start()` when the timer isn't running
```

Fix: `if t.running { t.restart(); } else { t.start(); }`.

### `size-animated`

Animating `width` or `height` of an element in a layout, or of one that holds a layout, runs the layout again on every frame and redraws what depends on the size, a shadow among it. A plain rectangle outside any layout, such as a level bar's fill, is not reported.

A size that follows a property with an `animate` of its own (`animate w` with `width: self.w`) animates as well: the lint reports that `animate` statement.

```text
warning[size-animated]: animating `width` runs the layout again every frame
  --> shell.slint:10:13
   |
10 |             animate width { duration: 100ms; }
   |             ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = help: animate `x`, `y`, `opacity` or a scale instead
```

```text
warning[size-animated]: animating `w` runs the layout again every frame
  --> shell.slint:54:13
   |
54 |             animate w { duration: 100ms; }
   |             ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
55 |             width: self.w;
   |                    ------- `width` follows it
   |
   = help: animate `x`, `y`, `opacity` or a scale instead
```

Fix: animate `x`, `y`, `opacity` or a scale instead.

### `for-long`

A plain `for` builds a row for every entry, shown or not. The lint reports a `for` over a list that can grow long (notification history, the application list, the clipboard history) outside a `ListView`.

```text
warning[for-long]: `for` builds a row for every entry of `Sample.items`, shown or not
  --> shell.slint:11:35
   |
11 |         for item in Sample.items: Text { text: item.name; }
   |                                   ^^^^
   |
   = help: show it in a `ListView`, which builds only the visible rows
```

Fix: show it in a `ListView`, which builds only the visible rows. A short list (workspaces, a handful of devices) stays a `for`. A count bounded by a literal, `min(3, Notifications.history.length)`, is not reported. Over a `Lists.filter-*` or `Lists.sort-*` answer the message names the entries `Lists` keeps.

### `measure-while-hidden`

An invisible element with no `x` or `y` in a parent that is not a layout holds its parent at least as large as itself, though nothing shows it. A `Text { opacity: 0; }` kept only to read its `preferred-width` is the usual case.

```text
warning[measure-while-hidden]: an invisible element holds its parent at least as large as itself
  --> shell.slint:11:13
   |
11 |     full := Text { opacity: 0; text: root.text; }
   |             ^^^^
   |
   = help: give it `x: 0;` if it only measures, or delete it
```

Fix: give it `x: 0;` if it only measures, which takes it out of the parent's size and keeps its `preferred-width`; delete it otherwise.

### `rate-overridden`

A window follows a rate-driven property at the shortest interval any of its bindings asks, and a plain read asks the property's default. An `-every(interval)` ask is reported when another read of the property in the same window, at the ask's `if` or `for` or outside it, asks a shorter one: that read exists whenever the ask does, so the ask changes nothing and the window samples faster than written.

```text
warning[rate-overridden]: `System.memory-every(3s)` has no effect
  --> shell.slint:12:40
   |
11 |     Text { text: "" + System.memory.total; }
   |                  ------------------------- asks every 2 s
12 |     if System.has-memory: Text { text: "" + System.memory-every(3s).total; }
   |                                        ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = note: a window follows a property at the shortest interval it asks
   = help: ask the same interval everywhere, or move the faster read under the `if` that needs it
```

A shorter read under an `if` that the ask is not under, or in another window, does not override it. A bare read is never reported, and an interval that is not a constant is skipped.

Fix: ask the same interval everywhere, or move the faster read under the `if` that needs it.

### `transform-not-drawn`

The software renderer, the default, does not draw `transform-rotation` or `transform-scale`: the element draws untransformed. `atria check --renderer gpu` (or `ATRIA_RENDERER=gpu`) skips this lint. Otherwise the lint reports every binding of either, and of `transform-scale-x` and `transform-scale-y`. A `transform-origin` alone is not reported.

```text
warning[transform-not-drawn]: `transform-rotation` is not drawn by the software renderer
 --> shell.slint:8:29
  |
8 |         transform-rotation: 45deg;
  |                             ^^^^^^ draws untransformed
  |
  = note: the check assumes the software renderer, the default; `--renderer gpu` or `ATRIA_RENDERER=gpu` skips this lint
  = help: animate the size, the position or the opacity instead, or draw the shape with a `Path`
```

Fix: animate `width` and `height`, `x`, `y` or `opacity`, or draw the shape with a `Path`. A config that needs the transform runs the shell and the check with `--renderer gpu` ([frames and animations](performance/frames.md#the-renderer)) and allows the lint where it is meant.

### `backdrop-blur-not-drawn`

The software renderer, the default, does not draw `backdrop-blur`: the rectangle draws without the blur. Only the GPU renderer does, and it blurs what the same window drew under the rectangle, never another window's content. `atria check --renderer gpu` (or `ATRIA_RENDERER=gpu`) skips this lint. Otherwise the lint reports every binding of `backdrop-blur`.

```text
warning[backdrop-blur-not-drawn]: `backdrop-blur` is not drawn by the software renderer
 --> shell.slint:8:24
  |
8 |         backdrop-blur: 8px;
  |                        ^^^^ draws without the blur
  |
  = note: the check assumes the software renderer, the default; `--renderer gpu` or `ATRIA_RENDERER=gpu` skips this lint
  = note: the GPU renderer blurs only what the same window drew under it
  = help: draw a translucent `background` without the blur
```

Fix: a translucent `background` alone, or `--renderer gpu` ([frames and animations](performance/frames.md#the-renderer)) with the lint allowed where the blur is meant.

### `call-per-frame`

A binding that reads `animation-tick()`, directly or through a property that does, runs whole on every frame. A call of a `pure function` (or a `pure callback` the config implements) in it whose arguments don't read the tick, directly or through such a property, gives the same result every frame. Only calls are reported, not arithmetic or property reads.

```text
warning[call-per-frame]: `sway(…)` runs every frame with arguments that don't change
  --> shell.slint:19:17
   |
19 |         y: root.sway(3) + animation-tick() / 1ms * 1px;
   |                 ^^^^
   |
   = help: move it into a property of its own, which runs once
```

Fix: move the call into a property of its own, which runs once, and read the property.

### `text-transform-uncached`

With the GPU renderer, a `Text` under an animated `transform-rotation` or `transform-scale` (an `animate`, or a binding that reads `animation-tick()`) is drawn again on every frame, unless a `cache-rendering-hint: true` layer on the element that turns, or between it and the text, holds it. `atria check` assumes the software renderer, which doesn't draw the transform ([`transform-not-drawn`](#transform-not-drawn)): the lint runs with `--renderer gpu` or `ATRIA_RENDERER=gpu` only.

```text
warning[text-transform-uncached]: this text is drawn again on every frame of its rotation
  --> shell.slint:16:9
   |
16 |         animate transform-rotation { duration: 1s; }
   |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
17 |         Text { text: "rotates"; }
   |         ---- drawn again
   |
   = help: set `cache-rendering-hint: true` on it or on the element that turns, and compare its edges
```

Fix: set `cache-rendering-hint: true` on the element that turns, and compare the text's edges: a cached layer sits on a whole pixel and a rotated one is sampled ([frames and animations](performance/frames.md#rotated-or-scaled-text)).

## Bindings and lists

### `bound-assigned`

Assigning a property removes its binding, so it stops following what it depends on. The lint reports an assignment to a property whose binding depends on other properties, and a binding of an `in-out` property that its component assigns itself: a `CheckBox` toggles `checked`, a `Slider` sets `value`, a component of the config writes `root.open = false` ([binding and assignment](slint-for-shells.md#binding-and-assignment)). A property with a constant start value is fine to assign.

```text
warning[bound-assigned]: assigning `mirrored` removes its binding
  --> shell.slint:15:13
   |
11 |     property <int> mirrored: root.source + 1;
   |                              ---------------- the binding it removes
...
15 |             root.mirrored = 3;
   |             ^^^^^^^^^^^^^^^^^
   |
   = note: `mirrored` then stops following what the binding depends on
   = help: keep the changing value in a property of its own, or bind with `<=>`
```

```text
warning[bound-assigned]: `CheckBox` assigns `checked` itself, which removes this binding
  --> shell.slint:51:29
   |
51 |         CheckBox { checked: root.source; }
   |                             ^^^^^^^^^^^^
   |
   = note: `checked` then stops following what the binding depends on
   = help: bind with `<=>`, or show the value with an `in` property and act in a handler
```

Fix: keep the changing value in a property of its own, or bind with `<=>`. A binding meant to hold only until the first assignment is fine: silence it. For a component's own assignment, bind with `<=>`, or show the value through an `in` property and act in a handler. An instance whose `enabled` is `false`, and an assignment under an `if` on a property the instance leaves `false` (a `Button` that isn't `checkable`), are not reported.

### `list-field-unknown`

A literal field name of a `Lists` condition or `field` argument that the row type does not have matches nothing. The help lists the fields. A name built at run time is not checked at check time: the running shell logs it once.

```text
warning[list-field-unknown]: `di` is not a field of `NetworkDevice`
  --> shell.slint:11:28
   |
11 |         for index in Lists.filter-network-device(Network.devices, [Lists.equals("di", "wlan0")]): Text { text: "typo"; }
   |                            ^^^^^^^^^^^^^^^^^^^^^ matches nothing
   |
   = help: use one of `access-point`, `connection`, `dns`, `has-access-point`, `has-connection`, `has-link-speed`, `hw-address`, `id`, `ipv4`, `ipv4-gateway`, `ipv6`, `ipv6-gateway`, `kind`, `link-speed`, `state`
```

Fix: spell the field as the row's reference page does ([lists](lists.md)).

### `list-pattern-invalid`

A literal pattern of a `Lists.matches` condition that is not a regular expression of the regex crate matches nothing. A pattern built at run time is not checked at check time: the running shell logs it once.

```text
warning[list-pattern-invalid]: the pattern `(foot` doesn't compile
  --> shell.slint:11:74
   |
11 |         for index in Lists.filter-network-device(Network.devices, [Lists.matches("id", "(foot")]): Text { text: "bad"; }
   |                                                                          ^^^^^^^ matches nothing
   |
   = note: found open group without closing ')'
   = help: fix the regular expression
```

Fix: write a pattern the regex crate accepts; a literal parenthesis is `"\\("` in a Slint string.

### `allow-unused`

An `allow` comment that names no rule is a typo or a removed rule; one that silences nothing is stale. A rule that did not run cannot be judged: `atria check --renderer gpu` skips the rules about what the software renderer leaves out, and a comment in code no window reaches is not read.

```text
warning[allow-unused]: `no-such-rule` names no rule
  --> shell.slint:17:21
   |
17 |     // atria: allow(no-such-rule)
   |                     ^^^^^^^^^^^^ unknown rule
   |
   = help: remove it, or spell a rule from the lints page of `atria docs`
```

```text
warning[allow-unused]: the allow of `for-long` silences nothing
  --> shell.slint:19:15
   |
19 |     // atria: allow(for-long)
   |               ^^^^^^^^^^^^^^^
   |
   = help: remove it
```

Fix: remove the comment, or spell the rule as the [lints reference](reference/lints.md) does. `allow(allow-unused)` on the line or the line before silences the finding like any other.

## Library elements

### `secret-field-handler-replaced`

A `SecretField` clears itself through its own `accepted` and `edited` handlers: `accepted` calls `submitted(secret)` and clears the text, `edited` calls `typed()` and restarts `clear-after`. A handler written there replaces them, and the secret stays in the field, on a lock screen too.

```text
warning[secret-field-handler-replaced]: `accepted` replaces `SecretField`'s own handler
  --> shell.slint:11:9
   |
11 |         accepted => { }
   |         ^^^^^^^^^^^^^^^
   |
   = note: the field's own handler calls `submitted` and clears the text: without it the secret stays in the field
   = help: handle `submitted(secret)` for Return, and `field.clear()` after sending by a button
```

Fix: use `submitted(secret)` for Return and `typed()` for an edit.

### `click-area-handler-replaced`

A `ClickArea` makes its callbacks (`clicked-with`, `pressed-with`, `released-with`, `held`, `clicked`, `stepped`) in its own `pointer-event` and `scroll-event` handlers. A handler written there replaces them, and the callbacks are never called.

```text
warning[click-area-handler-replaced]: `pointer-event` replaces `ClickArea`'s own handler
  --> shell.slint:12:9
   |
12 |         pointer-event(event) => { }
   |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^
   |
   = note: the area's own handler calls `clicked-with`, `pressed-with`, `released-with`, `held` and `clicked`
   = help: use `clicked-with`, `pressed-with`, `released-with` and `held`, or a `TouchArea` to handle `pointer-event` yourself
```

Fix: use the callbacks, or a `TouchArea` where the handler is the point.

## Input

### `focus-scope-over-areas`

A `FocusScope` that fills its parent lies over the areas before it. Its `focus-on-click` takes the focus on the first press and accepts it there, so the area under it gets an exit and no press: the first click after the pointer arrives is lost. A `FocusScope` with a size of its own, with an area inside, or with `focus-on-click: false` is not reported.

```text
warning[focus-scope-over-areas]: this `FocusScope` takes the first press of the areas under it
 --> shell.slint:9:5
  |
9 |     FocusScope { }
  |     ^^^^^^^^^^
  |
  = note: it lies over the areas before it, and the press that gives it the focus is accepted there and never reaches them
  = help: wrap the content in it, or set `focus-on-click: false`
```

Fix: wrap the content in the `FocusScope`, or set `focus-on-click: false` where it only handles keys.
