# AttemptStatus

An enum of the `@atria` library, declared in `attempt.slint`.

Where an attempt is. A service's `<action>-attempt(target)` answers a struct that has one as
`status`, with the typed `failure` beside it. Any window, key binding and `atria msg` sees the
same attempt, and it belongs to the target, not to the row that shows it, so rows made again
keep it. An ended attempt stays while a window calls its `-attempt` and goes a moment after the
last one stops, so a window shown again within that moment reads the end it missed. The
`failure.reason`s of every global start with `failed`, `unavailable`, `not-found`,
`not-allowed`, `timed-out` and `invalid`, then its own; a service may add reasons.

```slint
import { AttemptStatus } from "@atria/lib.slint";
```

## Values

- `idle`: Nothing to show: it was never tried, or it ended and nothing watched it for a moment.
- `waiting`: Called while the service is unavailable. It becomes `busy` when the service is back, or `failed` (`unavailable`) after the service's wait.
- `busy`: Sent and not ended; for a query, not answered yet.
- `done`: It worked.
- `failed`: It didn't: `failure` says why.
