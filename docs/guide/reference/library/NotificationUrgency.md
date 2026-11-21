# NotificationUrgency

An enum of the `@atria` library, declared in `notifications.slint`.

How much a notification asks for attention (`urgency` hint): a critical one neither expires nor
waits for do-not-disturb to end.

```slint
import { NotificationUrgency } from "@atria/notifications.slint";
```

## Values

- `low`: Low, such as "joined the network".
- `normal`: Normal, the default.
- `critical`: Critical, such as "battery almost empty". Never expires, and pops up despite do-not-disturb.
