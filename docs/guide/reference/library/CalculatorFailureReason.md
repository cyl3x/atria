# CalculatorFailureReason

An enum of the `@atria` library, declared in `calculator.slint`.

Why an expression has no value.

```slint
import { CalculatorFailureReason } from "@atria/calculator.slint";
```

## Values

- `failed`: It didn't work, and the service doesn't say why.
- `unavailable`: The helper that evaluates isn't running, ended, or couldn't evaluate it. The next expression starts a new one.
- `not-found`: What the call names isn't there.
- `not-allowed`: The call is refused: it isn't allowed now, or the service has no permission.
- `timed-out`: It took longer than half a second and was stopped.
- `invalid`: numbat refused it: it doesn't parse or type check, or it failed while running, such as a division by zero. `detail` is numbat's message.
- `too-long`: It is longer than 1000 characters and wasn't evaluated.
