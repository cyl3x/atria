# GreetdFailureReason

An enum of the `@atria` library, declared in `greetd.slint`.

Why the conversation failed: what `Greetd.login-attempt` says when it has failed.

```slint
import { GreetdFailureReason } from "@atria/greetd.slint";
```

## Values

- `failed`: It didn't work: greetd failed, such as in starting the session. `detail` is greetd's description.
- `unavailable`: The service isn't running, or greetd went away while it worked.
- `not-found`: What the call names isn't there.
- `not-allowed`: A session is starting already, and takes no new login.
- `timed-out`: It didn't end in time.
- `invalid`: The login names nobody: an empty user.
- `wrong-secret`: Authentication refused: a wrong password, an expired or locked account. `detail` is greetd's description, such as PAM's `Authentication failure`.
- `cancelled`: `cancel` ended the login. It is not a failure to show.
