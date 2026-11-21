# NotificationHold

A component of the `@atria` library, declared in `notifications.slint`.

Holds the banners while it exists: no banner expires, and when the last one goes each banner
gets the time it had left, at least two seconds. Place it where something keeps banners from
being read: `if area.has-hover: NotificationHold {}` on the banner stack, or
`if State.panel != "": NotificationHold {}` where panels cover or hide it.

It acts while it exists in a counting window.

```slint
import { NotificationHold } from "@atria/notifications.slint";
```
