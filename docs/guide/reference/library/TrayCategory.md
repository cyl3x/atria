# TrayCategory

An enum of the `@atria` library, declared in `tray.slint`.

What kind of item it is.

```slint
import { TrayCategory } from "@atria/tray.slint";
```

## Values

- `application-status`: An application's own status, such as a mail client's. Also any category the item names that the specification doesn't.
- `communications`: A messenger's.
- `system-services`: A system service's, such as an update notifier's.
- `hardware`: A device's, such as a battery or a network.
