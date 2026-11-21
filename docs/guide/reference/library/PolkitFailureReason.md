# PolkitFailureReason

An enum of the `@atria` library, declared in `polkit.slint`.

Why an answer failed: what `Polkit.answer-attempt` says when it has failed.

```slint
import { PolkitFailureReason } from "@atria/polkit.slint";
```

## Values

- `failed`: It didn't work, and the service doesn't say why.
- `unavailable`: The service isn't running, or went away while the answer was checked.
- `not-found`: The request isn't the one being answered: polkitd replaced or ended it, or it was cancelled.
- `not-allowed`: The request takes no answer now: PAM hasn't asked, or an answer is being checked.
- `timed-out`: It didn't end in time.
- `invalid`: The answer isn't one PAM can take: it has a line break, or is longer than 510 bytes.
- `wrong-secret`: PAM refused the answer. The helper asks again, and `failures` counts it.
- `ended`: The helper ended without a verdict (a locked account, or a helper that broke): only `cancel` or another identity ends the request. `detail` is what it reported.
