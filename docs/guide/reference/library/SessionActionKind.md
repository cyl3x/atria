# SessionActionKind

An enum of the `@atria` library, declared in `session.slint`.

A power action of the machine.

```slint
import { SessionActionKind } from "@atria/session.slint";
```

## Values

- `power-off`: Switches the computer off.
- `reboot`: Restarts the computer.
- `suspend`: Suspends to memory.
- `hibernate`: Suspends to disk.
- `log-out`: Ends the shell's own login session, which closes every program in it.
