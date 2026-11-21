# SystemFailureReason

An enum of the `@atria` library, declared in `system.slint`.

Why a signal wasn't sent: what `System.signal-attempt` says when it has failed. The shared
reasons are all it needs: a process that ended is `not-found`, another user's process
`not-allowed`, and the kernel's refusal `failed` with its message.

```slint
import { SystemFailureReason } from "@atria/system.slint";
```

## Values

- `failed`: The kernel refused; `detail` says why.
- `unavailable`: The service isn't running, or went away meanwhile.
- `not-found`: The process has ended, or its pid belongs to another process now.
- `not-allowed`: Another user owns the process (the service signals only the user's own).
- `timed-out`: It didn't end in time.
- `invalid`: The id isn't a process id.
