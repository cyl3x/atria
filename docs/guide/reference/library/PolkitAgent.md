# PolkitAgent

A component of the `@atria` library, declared in `polkit.slint`.

Makes the shell the session's authentication agent while it exists: polkit's requests show in
`Polkit.request`, answered by `answer`, `select-identity` and `cancel`. Place it in a `Logic`
window, with the dialog that shows them.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { PolkitAgent } from "@atria/polkit.slint";
```
