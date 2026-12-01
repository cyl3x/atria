# PinentryFailureReason

An enum of the `@atria` library, declared in `pinentry.slint`.

Why an answer failed: what `Pinentry.answer-attempt` says when it has failed.

```slint
import { PinentryFailureReason } from "@atria/pinentry.slint";
```

## Values

- `failed`: It didn't work, and the service doesn't say why: the pinentry program left before the answer reached it, or the shell stopped listening for it.
- `unavailable`: The service isn't running, or went away while the answer was under way.
- `not-found`: The request isn't the one being asked: gpg-agent replaced or ended it.
- `not-allowed`: The call is refused: it isn't allowed now, or the service has no permission.
- `timed-out`: It didn't end in time.
- `invalid`: The answer doesn't fit the request: it isn't a `pin` request.
- `wrong-secret`: gpg-agent refused the answer, such as a wrong passphrase: it asks again as a new request (a new `request.id`) whose `error` has the same words. `detail` is what gpg-agent said, such as `Bad Passphrase (try 2 of 3)`.
- `mismatch`: The two fields of a new passphrase differed: the request stays. `detail` is what gpg-agent gave for it, or a line of English where it gave none.
