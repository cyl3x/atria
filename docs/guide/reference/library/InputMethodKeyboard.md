# InputMethodKeyboard

A component of the `@atria` library, declared in `inputmethod.slint`.

Watches the text fields of other clients: place it in the keyboard's window, which must be a
`Logic`, since the keyboard has to learn that a field went active before it shows. It takes the
seat's one input-method slot while it exists, so the compositor refuses an input method that
starts later (fcitx5). Nothing is bound while none is placed.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { InputMethodKeyboard } from "@atria/inputmethod.slint";
```
