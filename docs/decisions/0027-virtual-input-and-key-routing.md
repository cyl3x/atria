# 0027. Keys go only to the shell's own windows; on-screen keyboards and the pad type through Wayland's virtual devices, only where the user allows it

Status: accepted

## Context

Injecting keys into another application is a privileged act. A config must not gain it by importing a global. Yet an on-screen keyboard and a controller's desktop mode have to type into other clients.

## Decision

- `Keyboard.send(text, modifiers)`, `press` and `release` deliver keys to the shell's own windows only: to the window that has the keyboard (the popup opened last over it), and for `send` to the calling window while none has it. `text` is Slint's own key text (`Key.DownArrow`). Delivery is a platform request dispatched by the event loop, so a handler never runs inside the callback that sent the key.
- A controller's keys take the same path: they go to the window with the keyboard unless that window declares `pad-key`.
- Typing into other clients is a separate act with its own grants:
  - the `InputMethod` global uses `zwp_input_method_v2` to learn that a field takes input and to commit text, and `zwp_virtual_keyboard_v1` for keys that are not text. Committed text needs no keymap. It works only when the user started the shell with `ATRIA_INPUT_METHOD` set to `touch` (bound while the seat has a touch device) or `always`; otherwise `availability` is `not-configured`. It is bound only while an `InputMethodKeyboard` is placed.
  - the pad's desktop mode uses `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1` on a connection of the pad service's own, made when the mode turns on and closed when it turns off. The keyboard uploads the seat's own keymap, read from a `wl_keyboard` the connection binds.
- The shell's own windows are typed into through `Keyboard`; the platform has no text-input client, so a third-party on-screen keyboard cannot type into them.
- An on-screen keyboard of the shell shows itself on `Keyboard.touch-typing`, which the platform sets from the shell's own windows: true when a finger lifts on a window whose focused element is a text field, false when the field loses focus, its window loses the keyboard or hides, a hardware key arrives, or a pointer button is pressed. `Keyboard.input-type` says the kind of field, so a keyboard can show a number pad.

## Consequences

- The virtual devices reach this compositor's seat only and need no privilege, and they go with the connection. A uinput device would reach every session and text console.
- Desktop mode needs a compositor with both protocols; every wlroots one has them, GNOME and KDE do not. Controller mappers that use uinput work anywhere and are not ours.
- One input method per seat: a compositor refuses a second, so fcitx5 and an on-screen keyboard exclude each other.
- The grant lives outside the config, in the environment of the shell process.

## Alternatives considered

- Typing through uinput: a root-owned device that outlives a session switch.
- Letting `Keyboard.send` reach other clients: privilege from an import.

See [Wayland platform](../development/wayland-platform.md).
