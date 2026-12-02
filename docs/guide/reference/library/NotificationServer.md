# NotificationServer

A component of the `@atria` library, declared in `notifications.slint`.

Makes the shell the desktop's notification server while it exists: it owns
`org.freedesktop.Notifications` and answers the applications' calls, also while every bar is
hidden. Without one the history and do-not-disturb stay, and no application's notification
arrives.

It also sets how long banners stay and how many show at once.

It acts while it exists in a counting window. Elements in several windows are joined per
parameter.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { NotificationServer } from "@atria/notifications.slint";
```

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `low-timeout` | `in` | `duration` | `5000ms` | How long a low-urgency banner stays when its application asks for the default. A timeout the application names wins, and a critical banner never expires. Applies to banners that arrive after it is set. Elements in several windows join at the largest. |
| `normal-timeout` | `in` | `duration` | `10000ms` | How long a normal-urgency banner stays when its application asks for the default, as `low-timeout` does. Elements in several windows join at the largest. |
| `max-banners` | `in` | `int` | `10` | How many banners show at once, 10 unless set; 0 for no limit, which gives way to another element's number. A newer banner past the limit waits with `banner` false and no timer running, and shows once one leaves, in arrival order, with its whole time. A banner that starts to leave, lingering or not, frees its slot. One that ends while it waits (do-not-disturb, `mark-seen`, a dismissal) never shows. A critical banner never expires, so with a limit of 1 it keeps the later banners waiting until it is dismissed. Lowering the limit keeps the banners that already show. Elements in several windows join at the largest. |
