# Keyboard

A global of the `@atria` library, declared in `window.slint`.

The keyboard's state, the same in every window, set by the runtime, and the keys a config sends
to its own windows, for navigation without a keyboard: a controller's D-pad, a wheel, a touch
button. The compositor reports the locks only to the window that has the keyboard; see `caps-lock`.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `caps-lock` | `in` | `bool` | Caps Lock is on, in every window when the shell can read the keyboards' event devices (`/dev/input/event*`, usually through the `input` group, which also lets every program of the user read what is typed): on while any keyboard's LED is. Otherwise the compositor reports it only to the window that has the keyboard, so it is right in a window that has it (a lock screen, a password or search field) and stale in one that doesn't (a bar, an OSD): it keeps the last value from when a window last had the keyboard, and is off until then. |
| `num-lock` | `in` | `bool` | Num Lock is on, as `caps-lock` is. Off until a keyboard's LEDs are read or a window has had the keyboard. |
| `modifiers` | `in` | `KeyboardModifiers` | The modifiers held while a window of the shell has the keyboard; all false while none has it. A window that gets the keyboard sees the modifiers that came with it before `Surface.keyboard-focused` turns true, so a switcher that opens with Alt already up closes at once: `property <bool> released: root.open && Surface.keyboard-focused && !Keyboard.modifiers.alt;` with `changed released => { if root.released { root.activate(); } }`, where `activate` clears `open`, so a release its `key-released` handler already took doesn't commit twice. |
| `touch-typing` | `in` | `bool` | A text field of the shell has the focus, and the latest input the shell took was a touch on that field's window: show an on-screen keyboard while it's true, even with a hardware keyboard connected: `shown-while: Keyboard.touch-typing;`. A tap anywhere on a window whose field has the focus counts, the lock screen's password field included. It turns false when the field loses the focus, its window loses the keyboard or hides, a key comes from the seat's keyboard, or a pointer button is pressed in any window of the shell. `send`, `press` and `release` don't change it, and neither do touches on a window with `KeyboardFocus.none`, the on-screen keyboard's own. The same in every window; fields of other clients are not covered (`InputMethod` is for those). |
| `input-type` | `in` | `InputType` | The `input-type` of the text field `touch-typing` is about (`text`, `password`, `number` or `decimal`), so a keyboard can show a number pad; it keeps the last value while `touch-typing` is false. |

## Actions

| Signature | Description |
|---|---|
| `callback dismiss()` | Ends `touch-typing` until the next touch that would start it, as an on-screen keyboard's hide key does: a tap on the field shows the keyboard again. Changes nothing while `touch-typing` is false. |
| `callback send(text: string, modifiers: KeyboardModifiers)` | Presses and releases a key, with the modifiers held, as the keyboard would. `text` is what a key event carries: a `Key` from Slint (`Key.DownArrow`, `Key.Tab`, `Key.Return`, `Key.Escape`) or typed text (`"a"`). The window of the shell that has the keyboard gets it, the popup opened last over it if one is open, and then whichever element holds the focus there, exactly as a key from the keyboard: arrows reach a `FocusScope`'s `key-pressed`, `Key.Tab` and `Key.Backtab` move the focus, `Key.Escape` closes a popup. While no window of the shell has the keyboard (every window is `KeyboardFocus.none`, or another client has it), the window that called it gets the key. It reaches no other client: one cannot be typed into from a config.<br><br>The key arrives in the next event-loop iteration, not inside the call. |
| `callback press(text: string, modifiers: KeyboardModifiers)` | Presses a key and keeps it down, for a key that acts when touched and repeats or waits for its release (an on-screen keyboard). The modifiers go down before it. Everything else is as for `send`; a key pressed and never released stays down for the focused element, so release it when the press ends, including when the touch is cancelled. |
| `callback release(text: string, modifiers: KeyboardModifiers)` | Releases a key `press` held, then its modifiers. It goes to the window that has the keyboard when it is called, which is not the window of the press if the keyboard moved in between. |

## Use

```slint
import { Keyboard } from "@atria/lib.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/greeter`, `examples/noctria` and 5 more.

How-to: [A window that takes keys](../../how-to/keyboard-focus.md), [Touch keys](../../how-to/touch.md).
