# Surface

A global of the `@atria` library, declared in `window.slint`.

The lifecycle of the window owning this copy of the globals, set by the runtime: whether it is
on screen, and whether it is asked to be, for enter and exit animations.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `shown` | `in` | `bool` | Whether the window is shown: false while a window that starts hidden is hidden, and before the first show. It changes when the window is mapped and unmapped, and stays true while it lingers. Bind it to pause what only matters on screen, such as a `Timer`'s `running`. Only a counting window's reads, asks and placed elements make a service work. A window on an output the compositor has powered off (a `per-output` window on its own output, any other window while every output is off) isn't shown until the power returns, and while the session is locked no window but a `LockWindow` is: the compositor shows nothing else, so nothing in them is read or sampled until it unlocks. |
| `visible` | `in` | `bool` | Whether the window is asked to be on screen, for its enter and exit animations: false at first, true one frame after the window is shown (its first frame draws the `false` state, so a fade-in always plays), false again as soon as it is asked to hide (`Shell.hide`, a toggle, `shown-while` ending), while `LayerWindow.linger` keeps it mapped so the exit can play; true again if it is shown during the linger. Bind what animates to it: `opacity: Surface.visible ? 1 : 0; animate opacity { duration: root.linger; }`. `shown` stays true while the window lingers. |
| `keyboard-focused` | `in` | `bool` | Whether the window has the keyboard: true from the compositor giving it the keyboard focus until it takes it away, and false again when the window hides. A window that takes keys only on a click (`KeyboardFocus.on-click`) has it after the first click; one with `exclusive` focus from its first frame. A popup of the window doesn't take it away on sway, and one that closes on clicks makes the window exclusive while it is open: true then too. Bind a focus cue to it, or close an on-demand panel when it falls to false after having been true: `property <bool> focused: Surface.keyboard-focused;` and `changed focused => { if !focused { Surface.hide(); } }`. |
| `pointer-over` | `in` | `bool` | Whether the pointer is over the window or one of its popups: true from the pointer entering the window's surface, or a popup of it, until it leaves them all; a move from a bar into its menu keeps it true. False while the window is hidden, and for every window but a lock window while the session is locked. A touch screen sets nothing: a finger isn't a hovering pointer. It changes on enter and leave only. Bind it to what should stay while the pointer is on the window. |
| `blur-active` | `in` | `bool` | `LayerWindow.blur-active`. |
| `argument` | `in` | `string` | What the last show passed: the `argument` of `Shell.show-with`, or of `atria msg show NAMESPACE ARGUMENT`; empty after any other show (`Shell.show`, `Shell.toggle`, `shown-while`, `atria msg show NAMESPACE`) and before the first. It is set before the window's `shown()` and its first frame, and stays while the window is hidden, so the content that fades out still reads it. A `show-with` to a shown window changes it in place. |

## Actions

| Signature | Description |
|---|---|
| `callback show()` | Shows this window, as `Shell.show` with its own namespace does; for a `per-output` window, its own instance, on its own output only. What a window writes where it means itself: `clicked => { Surface.hide(); }`. |
| `callback hide()` | Hides this window (its own instance, for a `per-output` window), as `Shell.hide` does. |
| `callback toggle()` | Shows this window if it is hidden, hides it otherwise (its own instance, for a `per-output` window), as `Shell.toggle` does. |

## Use

```slint
import { Surface } from "@atria/lib.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/noctria`, `examples/features/chooser` and 11 more.

How-to: [A reusable control](../../how-to/component.md), [A window that fades in and out](../../how-to/fade-window.md), [A dropdown and a context menu](../../how-to/popup-menu.md), [A window that opens on a tab](../../how-to/window-argument.md).
