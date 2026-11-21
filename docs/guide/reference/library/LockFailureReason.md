# LockFailureReason

An enum of the `@atria` library, declared in `lock.slint`.

Why a lock or an answer failed: what `Lock.lock-attempt` and `Lock.answer-attempt` say when they
have failed.

```slint
import { LockFailureReason } from "@atria/lock.slint";
```

## Values

- `failed`: It didn't work, and the service doesn't say why.
- `unavailable`: The service isn't running, or went away while it checked.
- `not-found`: What the call names isn't there.
- `not-allowed`: The lock takes no answer or lock request now: the session isn't locked, is being unlocked, or the machine sleeps, or a wait after wrong answers isn't over.
- `timed-out`: The check didn't end by its deadline. Every service's reasons start with it.
- `invalid`: The call's arguments are no good.
- `wrong-secret`: The answer was refused: PAM said authentication failed, the account is locked, or the user isn't known.
- `error`: Authentication couldn't be carried out: PAM broke, or the method didn't run. `detail` is PAM's last message where it said one.
- `refused`: The compositor refused to lock, as it does while another client holds a lock, or the config has no `LockWindow`.
