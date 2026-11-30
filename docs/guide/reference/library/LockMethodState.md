# LockMethodState

An enum of the `@atria` library, declared in `lock.slint`.

Where one passive authentication method stands.

```slint
import { LockMethodState } from "@atria/lock.slint";
```

## Values

- `idle`: Nothing runs: the session isn't locked or the machine sleeps, or the method waits out the time between two of its conversations.
- `active`: A conversation runs; `message` is its last message.
- `paused`: The last conversation ended without a verdict worth stopping for (a refusal, a timeout): the next key, pointer or touch event on a lock window starts another.
- `unavailable`: The method can't check now (no reader, nothing enrolled, in use, a broken stack): tried again when an answer is sent or the machine wakes up.
- `exhausted`: Three conversations were refused in this lock: it doesn't start again before the next lock.
