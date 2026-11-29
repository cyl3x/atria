# PinentryAgent

A component of the `@atria` library, declared in `pinentry.slint`.

Makes the shell listen for gpg-agent's pinentry program while it exists: requests show in
`Pinentry.request`, answered by `answer`, `confirm`, `check-quality`, `stop-timeout` and
`cancel`. Place it in a `Logic` window, with the dialog that shows them.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { PinentryAgent } from "@atria/pinentry.slint";
```
