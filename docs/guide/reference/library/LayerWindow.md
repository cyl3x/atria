# LayerWindow

A component of the `@atria` library, declared in `window.slint`.

A window of the shell: a layer surface the runtime shows. A config's windows are the
components `shell.slint` exports that inherit it.

It's as large as its content on every axis it isn't stretched along: put the content in a
layout (`VerticalLayout`, `HorizontalLayout`); a layout made by `if` or `for` counts, as one
written without them does. A `width` or `height` on an element outside a layout doesn't size
the window; the element is centred in it, cut off where it's larger. Give a layout's items a
`min-height` and not the layout a `height`, which makes it ignore its vertical padding.
Its placement may be bound to anything, such as a setting: the window moves when it changes.
Whether it's per output and whether it `starts-hidden` are read when it's created.

A window may declare the events `callback shown();` and `callback hidden();` and handle them:
the runtime calls `shown` before the window's first frame, after `Surface.shown` is true and
before `Surface.visible` is, and `hidden` after the window is unmapped (after its `linger`) and
before any later show. A show while the window lingers, and an output that powers off and on
under a shown window, call neither. They are events of the window, not IPC handlers, and they
clear what a visit left (`hidden`) or start the next one (`shown`) without a `changed` on a
copy of `Surface.shown`.

While the output it is on is powered off (DPMS), the runtime hides it, so it draws and computes
nothing; it learns which outputs are off from the `wlr-output-power-management` protocol.
wlroots lets only one client hold an output's power control, so while the shell runs, a tool
that uses that protocol directly (`wlopm`) can't switch outputs.

```slint
import { LayerWindow } from "@atria/lib.slint";
```

Inherits `Window`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `namespace` | `in` | `string` | `"atria"` | The namespace compositors match rules against, such as `bar`. |
| `layer` | `in` | [`Layer`](Layer.md) | | The layer it lives on; `Layer.top` unless set. |
| `anchors` | `in` | [`Anchors`](Anchors.md) | | The output edges it is anchored to. |
| `margins` | `in` | [`Margins`](Margins.md) | | Its distance from the edges it's anchored to. |
| `exclusive-zone` | `in` | [`ExclusiveZone`](ExclusiveZone.md) | | The space it keeps other windows out of; `ExclusiveZone.respect` unless set. |
| `exclusive-size` | `in` | `length` | | What `ExclusiveZone.reserve` reserves. |
| `keyboard-focus` | `in` | [`KeyboardFocus`](KeyboardFocus.md) | | Which keyboard input it takes; `KeyboardFocus.none` unless set. |
| `pointer-input` | `in` | [`PointerInput`](PointerInput.md) | | Which parts take pointer input; with `PointerInput.regions`, the rectangles of `pointer-regions`, typically bound to elements' geometry so they follow it. |
| `pointer-regions` | `in` | \[[`PointerRegion`](PointerRegion.md)\] | | The rectangles that take pointer input when `pointer-input` is `PointerInput.regions`. |
| `blur-regions` | `in` | \[[`BlurRegion`](BlurRegion.md)\] | | The rectangles whose background the compositor blurs, typically bound to the geometry of the panels so they follow them. Draw the panel translucent there. Empty (the default) blurs nothing; a compositor that can't blur (`blur-active` stays false) ignores them. |
| `blur-active` | `out` | `bool` | `Surface.blur-active` | Whether the compositor blurs the window's background now: it can, and `blur-regions` isn't empty. Bind a panel's opacity to it to draw it translucent where blur works and opaque where it doesn't. False while the window is hidden. |
| `inhibit-idle` | `in` | `bool` | | Keeps the screen from blanking or locking while the window is shown. |
| `key-navigation` | `in` | `bool` | | Moves a keyboard cursor over the window's elements with the arrow keys (the controller's D-pad too) and activates the one under it with Return or Space: `Cursor` says where it is, and a control draws itself with a binding on it. Left and Right step an element that has increment and decrement actions (a `SliderArea`) instead. While a text input has the focus, the keys go to it. The window takes these keys before its elements do, so a window whose own `FocusScope` handles arrows leaves it off. Read when the window is created. |
| `escape-hides` | `in` | `bool` | | Hides the window, as `Shell.hide` does, when an Escape press reaches it and no element accepts it: a key handler that returns `accept` or a text field that takes the key keeps the window, and a popup of the window takes its own Escape first. Read when the window is created. |
| `output` | `in` | `string` | | The output the window is on, by name (`DP-1`, as `Screen.name` and `atria msg stats` name it); empty (the default) lets the compositor choose. A named output that doesn't exist keeps the window hidden, with a line in the log, and it shows when the output appears (and hides again when it goes). With `per-output`, the one window is on that output only, a bar on `DP-1`; read when the window is created. Without it, a change moves a shown window at once: its surface is made again on the new output, because layer shell can't move one. |
| `per-output` | `in` | `bool` | | One window on every output, following outputs as they come and go, or on the one `output` names; otherwise one window, on the output the compositor chooses. Each instance is shown and hidden on its own: `Shell.show` and `Shell.hide` act on all, `Shell.show-on`, `Shell.hide-on`, `Surface.show()` and `Surface.hide()` on one, and each follows its own `shown-while`. |
| `starts-hidden` | `in` | `bool` | | Whether the window exists hidden until `Shell.show` or IPC asks for it, instead of being shown when the config loads (the default). A hidden window shows the current state of every service, so its `changed` handlers run on every update, and its `Timer`s see current values. |
| `linger` | `in` | `duration` | | How long a window asked to hide stays mapped, so that an exit animation bound to `Surface.visible` can play; `0ms` (the default) unmaps it at once. While it lingers the window takes no keyboard and no pointer input, so keystrokes and clicks go where they would after the hide; showing it again cancels the unmap. Read when the window is created. |
| `hide-after` | `in` | `duration` | | Hides the window this long after it was last shown, as `Shell.hide` hides it (`linger` plays), so that an OSD needs no timer: `hide-after: 1500ms;`. `0ms` (the default) never hides it. Every show starts the countdown again: `Shell.show`, `Shell.toggle` that shows, the IPC `show`, `shown-while` turning true, and a show while the window lingers. Any other hide ends it. It counts for a window that `starts-hidden`, and is read when the window is created. |
| `reveal-edge` | `in` | `length` | | While the window is hidden, the thickness of a strip along its edge that shows the window when the pointer reaches it (or a finger touches it), as `Shell.show` does: a dock that hides needs no window of its own to sense the output's edge. `0px` (the default) keeps the window to what shows it. The strip is a transparent layer surface on the window's layer and output, with no frames and no timers, and it exists only while the window is hidden (not while it lingers) and the session isn't locked.<br><br>The edge is the one side the window is anchored to without an anchored opposite: `bottom` alone or with `left` and `right` is the bottom edge. The strip is as long as the window is along the edge (the output's whole side where the anchors stretch it) and sits on the output's edge, whatever margin the window keeps there: a pointer pushed against the edge reaches it. The margins along the edge apply to it. A window anchored to none, to two opposite sides only, or to a corner has no edge: the property does nothing there, and `atria check` warns. A `per-output` window has a strip on every output where it is hidden, and the pointer reaching the strip of one output shows the window on that output only. Hiding stays the config's (`shown-while`, `Shell.hide`, `escape-hides`): the runtime only reveals. Only a window that `starts-hidden` has it. The compositor sends the window no enter while the pointer stays where the strip was, so `Surface.pointer-over` and hover turn true at the pointer's next move over the window. |
| `group` | `in` | `string` | | A name that makes windows exclusive: showing a window hides the other shown windows with the same non-empty `group`, as `Shell.hide` does (`linger` plays), so a menu and a panel that must not be open together need no hide in their `shown()` handlers. The windows are hidden whenever one is shown by `Shell.show`, `Shell.toggle`, `shown-while` or IPC; windows that start shown aren't hidden at load. Empty (the default) is no group. Read when the window is created. |
| `shown-while` | `in` | `bool` | | Shows the window while the condition bound to it holds, and hides it when it stops, so that a dialog or a popup needs no code to show itself: `shown-while: Pinentry.has-request;`. Bind it in the component that inherits `LayerWindow`, with `starts-hidden: true`, which it needs: the runtime follows the condition of every window that starts hidden, however it binds it (its own body, `<=>`, a base component), and `atria check` warns (`shown-while-starts-shown`) about a window that binds it and starts shown, where it does nothing. The window is shown at once if the condition holds when it is created.<br><br>Only the changes count: the window is shown as `Shell.show` shows it when the condition turns true and hidden as `Shell.hide` hides it (`linger` plays) when it turns false. `Shell.show`, `Shell.hide`, `Shell.toggle` and IPC keep working in between, and the last one wins: a window that hides itself while the condition holds stays hidden until it turns false and true again. A `per-output` window follows it per instance: each output's window is shown while its own condition holds, and one that reads `Screen.name` or `Surface` state (the bar of its own output) differs between outputs. |
