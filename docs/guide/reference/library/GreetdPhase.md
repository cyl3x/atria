# GreetdPhase

An enum of the `@atria` library, declared in `greetd.slint`.

Where the login stands. Whether greetd is working (checking an answer, starting the session, or
waiting for a PAM module that waits itself, such as one for a security key's touch) is
`login-attempt`, which says why a login failed.

```slint
import { GreetdPhase } from "@atria/greetd.slint";
```

## Values

- `idle`: PAM asks nothing and has accepted nobody: before a login, while greetd works on one (`user-id` names whom, and `notices` say what PAM said), and after it failed or was cancelled (a new `login` tries again).
- `prompt`: PAM asks `prompt`; `answer` answers it.
- `authenticated`: PAM accepted the user; `start` starts a session.
- `started`: greetd starts the session once the greeter has exited, which the shell does by quitting.
