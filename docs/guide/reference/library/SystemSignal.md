# SystemSignal

An enum of the `@atria` library, declared in `system.slint`.

What a signal does to a process.

```slint
import { SystemSignal } from "@atria/system.slint";
```

## Values

- `term`: Asks it to end, which it may handle (saving its work) or ignore.
- `kill`: Ends it at once.
