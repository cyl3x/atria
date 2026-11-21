# Pad

A global of the `@atria` library, declared in `pad.slint`.

Game controllers, from the pad service on evdev: which are connected, the shell's wheel, and
desktop mode's virtual pointer and keyboard. A loaded window that references `Pad`, or declares
one of its handlers, starts the service, which reads the controllers from then on.

A global can't be implemented by a config, so the controllers' presses reach it as handlers its
windows declare, which the runtime calls like IPC handlers, once in every kind of window that
declares one, on the output with the focus for a per-output kind.

`pad-key-pressed` is a key for the shell's wheel, panels, and menus: `up`, `down`, `left`,
`right` (the D-pad, repeated while held), `confirm` (cross, Xbox's A), `back` (circle, B),
`next` (R1), and `prev` (L1). In desktop mode the D-pad, confirm, and back go to the focused
application as arrow keys, Return, and Escape instead, and `next` and `prev` are no key at all
(`pad-button-changed` still reports `l1` and `r1`), unless a counting window places
`PadKeysToShell`. A window with the keyboard that doesn't declare `pad-key-pressed` gets the
keys it does receive as key presses (arrows, Return, Escape, Tab, Shift+Tab: `Keyboard.send`),
so a panel handles the D-pad and the keyboard in one `key-pressed`; one that declares
`pad-key-pressed` gets the call, as every window that declares it does. A handler declared
`-> EventResult` takes the key by returning `EventResult.accept`: it isn't sent as a key press
to the window with the keyboard then, which is how a window that shows keys of its own (an
on-screen keyboard) keeps the D-pad from moving the text field too; `reject` and a handler with
no return type leave it to reach that window. `pad-button-changed` is a named button going down
and up, once each: `up`, `down`, `left`, `right`, `cross`, `circle`, `triangle`, `square`, `l1`,
`r1`, `l2`, `r2`, `guide`, `start`, `select`, `l3` (the left stick pressed in), and `r3`; the
first twelve are named by their position on a `PlayStation` controller. `guide` is also what
opens the wheel when held 0.4 s, and is reported on its own press and release either way.
`pad-wheel-changed(true)` is the wheel opening, `pad-wheel-changed(false)` its closing, which
`close-wheel`, its controller going away, or the service stopping causes.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the pad service runs and can see the controllers' device directory. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `controllers` | `in` | \[[`PadController`](PadController.md)\] | The controllers connected, keyed by `id`, in the order they came. |
| `layout` | `in` | [`PadLayout`](PadLayout.md) | The layout of the controller connected or pressed last, for button labels. |
| `wheel-open` | `in` | `bool` | Whether the wheel is open: a controller's PS or guide button was held for 0.4 s, and `close-wheel` hasn't been called since. |
| `stick-x` | `in` | `float` | The left stick of the controller that opened the wheel, from -1 (left) to 1 (right); 0 while the wheel is closed. |
| `stick-y` | `in` | `float` | The same stick from -1 (up) to 1 (down). |
| `desktop` | `in` | [`PadDesktop`](PadDesktop.md) | Desktop mode's state. |
| `has-desktop-failure` | `in` | `bool` | Whether `desktop-failure` says why; true while `desktop` is `failed`. |
| `desktop-failure` | `in` | [`PadFailure`](PadFailure.md) | Why desktop mode failed; meaningful while `has-desktop-failure`. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-grabbed(grabbed: bool)` | setter | Takes the controllers exclusively while the shell shows something they drive, so that a game reading the controller's input device doesn't get the same presses; `false` gives them back. Programs that read the controller's raw HID reports, such as Steam Input or SDL's HIDAPI drivers, still get them. A controller another program grabbed already stays with it, and a grab that fails is logged. While the session is locked nothing is grabbed. |
| `callback close-wheel()` | command | The shell closed the wheel: the stick is no longer followed, and the next long press opens it again. |

## Events

A window gets an event by declaring its handler as a public callback.

| Handler | When |
|---|---|
| `pad-key-pressed(key: PadKey)` | A key for the shell's wheel, panels, and menus, such as `up` or `confirm`. May return `EventResult`: `accept` takes the key. |
| `pad-button-changed(button: PadButton, pressed: bool)` | A button went down or up, such as `l2` or `guide`. |
| `pad-wheel-changed(open: bool)` | The wheel opened or closed. |

## Use

```slint
import { Pad } from "@atria/pad.slint";
```

Shown in `examples/features/pad`, `examples/cytria`, `examples/lock-shell`, `examples/features/keys`.
