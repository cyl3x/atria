# TrayStatus

An enum of the `@atria` library, declared in `tray.slint`.

Whether and how urgently an item wants to be seen.

```slint
import { TrayStatus } from "@atria/tray.slint";
```

## Values

- `passive`: Nothing to report: a tray may hide it.
- `active`: The usual state. Also any status the item names that the specification doesn't.
- `needs-attention`: Wants the user's attention: show its attention icon, if it has one.
