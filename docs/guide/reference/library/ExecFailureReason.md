# ExecFailureReason

An enum of the `@atria` library, declared in `exec.slint`.

Why a command didn't run: what `Exec.run-attempt` says when it has failed. A command that ran
and exited with a code is not a failure: its attempt is `done` and `exit-code` says how it
ended.

```slint
import { ExecFailureReason } from "@atria/exec.slint";
```

## Values

- `failed`: The shell couldn't be started for another reason, or its end couldn't be waited for.
- `unavailable`: The service isn't running, or went away meanwhile.
- `not-found`: `sh` isn't there.
- `not-allowed`: `sh` may not be run.
- `timed-out`: It didn't end in time.
- `invalid`: The command is empty.
