# OutputFailureReason

An enum of the `@atria` library, declared in `outputs.slint`.

Why `Outputs.test-attempt` or `Outputs.apply-attempt` has failed.

```slint
import { OutputFailureReason } from "@atria/outputs.slint";
```

## Values

- `failed`: It didn't work, and the service doesn't say why.
- `unavailable`: The service isn't running, or went away meanwhile.
- `not-found`: What the call names isn't there.
- `not-allowed`: A test or an apply is out, or the changes of an earlier `apply` wait for their confirmation: wait for the end of that, or `confirm` or `revert` it.
- `timed-out`: It didn't end in time.
- `invalid`: The request was wrong: nothing staged, an unknown output or mode, a scale of 0 or less, or no output left on.
- `refused`: The compositor refused the changes, or failed to apply them.
- `outdated`: The outputs changed while the transaction ran: try again.
