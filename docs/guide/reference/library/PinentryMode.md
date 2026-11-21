# PinentryMode

An enum of the `@atria` library, declared in `pinentry.slint`.

What the request asks of the user.

```slint
import { PinentryMode } from "@atria/pinentry.slint";
```

## Values

- `pin`: A passphrase or PIN: a hidden field, answered with `answer`.
- `confirm`: A question: `confirm(true)` for OK, `confirm(false)` for the third button where `has-not-ok-label`, `cancel` for the cancel button.
- `message`: A message with one button: `confirm(true)` closes it.
