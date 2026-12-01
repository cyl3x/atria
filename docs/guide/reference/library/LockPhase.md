# LockPhase

An enum of the `@atria` library, declared in `lock.slint`.

Where the lock stands.

```slint
import { LockPhase } from "@atria/lock.slint";
```

## Values

- `unlocked`: The session isn't locked.
- `locking`: A lock was asked for (`lock`, `loginctl lock-session`, a suspend): the `LockWindow`s are being shown, and the session isn't locked until the compositor says so.
- `locked`: The compositor locked the session: it shows nothing but the `LockWindow`s, and the authentication methods run.
- `unlocking`: A method accepted and the compositor is unlocking the session. The service unlocks the compositor only in this phase.
