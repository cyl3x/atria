# InputMethod

A global of the `@atria` library, declared in `inputmethod.slint`.

The text field of another client that has the keyboard and wants text, on a compositor with
`zwp_input_method_v2` and `zwp_virtual_keyboard_v1`, from the protocols service.

It exists for an on-screen keyboard that types into other applications, and only where the user
allowed that when starting the shell (`ATRIA_INPUT_METHOD`, `touch` or `always`; the default is
off, and `availability` says `not-configured`). Only clients that enable text input are seen.
The shell's own windows are typed into with `Keyboard`, not through this. Another input method
on the seat (fcitx5) makes `availability` `in-use`, and a compositor without
`zwp_input_method_v2` `not-supported`.

`press` and `release` send keys that aren't text through a virtual keyboard that has the seat's
own keymap, to whatever client has the keyboard, whether or not it has a text field `active`:
they need the same grant and an `InputMethodKeyboard`, and do nothing without them.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the input method works: the service reaches the compositor, the shell was started allowing it, the compositor has `zwp_input_method_v2` and no other input method holds the seat. `availability` says which of them is missing: `starting` until the compositor answered or while nothing places an `InputMethodKeyboard`, `not-configured`, `not-supported` or `in-use`. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `waiting-for-touch` | `in` | `bool` | Whether the shell waits for a touch device before it takes the input method: it was started with `ATRIA_INPUT_METHOD=touch` and the seat has none. |
| `active` | `in` | `bool` | Whether a text field of another client has the keyboard and wants input. |
| `purpose` | `in` | [`InputMethodPurpose`](InputMethodPurpose.md) | What the field wants to be filled with. |
| `surrounding-text` | `in` | `string` | The text around the cursor. Empty for a password, a PIN and a field that hides its text. |
| `cursor` | `in` | `int` | The cursor's offset in `surrounding-text`, in bytes. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback commit(text: string)` | command | Puts `text` into the field. Does nothing while no field is `active`, and for a text with a NUL. A long text goes in parts. |
| `callback delete(before: int, after: int)` | command | Deletes `before` bytes before the cursor and `after` bytes after it.<br><br>It does nothing while no field is `active`, and for a count that is negative or a million or more. |
| `callback press(key: string)` | command | Presses `key` on the seat's keyboard and holds it until `release`.<br><br>It goes to the client that has the keyboard, for what isn't text: Backspace where a field sent no text, arrows, Return, Tab, Escape, Ctrl combinations, and text for a client that never enables text input. `key` is a `Key` value (`Key.Backspace`, `Key.LeftArrow`) or one character, typed with the Shift or `AltGr` its place in the layout needs. A modifier (`Key.Control`, `Key.Shift`, `Key.Alt`, `Key.AltGr`, `Key.Meta`) is held until its `release`, and counts for the keys pressed meanwhile. A key the layout can't type is ignored. Only while `available`. |
| `callback release(key: string)` | command | Releases `key`, which `press` held. Does nothing for a key that isn't held. |

## Use

```slint
import { InputMethod } from "@atria/inputmethod.slint";
```

Shown in `examples/features/input-method`, `examples/cytria`, `examples/gnotria`.
