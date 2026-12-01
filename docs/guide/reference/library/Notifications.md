# Notifications

A global of the `@atria` library, declared in `notifications.slint`.

The desktop's notifications, from the notifications service: the notification server on the
session bus, with its history and do-not-disturb. The server owns the bus name only while a
`Logic` window places `NotificationServer {}`.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service runs; it doesn't while the session bus can't be reached with a `NotificationServer` placed. The rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `serving` | `in` | `bool` | Whether it's the desktop's notification server: false while no `NotificationServer` is placed, and while another server holds the name. |
| `notifications` | `in` | \[[`Notification`](Notification.md)\] | Newest first: the banners and the history alike. Rows are keyed by `id`. |
| `banners` | `in` | \[[`Notification`](Notification.md)\] | The notifications that show as banners now, newest first: those of `notifications` whose `banner` is set and the ones whose banner has left within the linger a placed `NotificationLinger` asks for, in their places, with `leaving` set. A dismissed one leaves `notifications` at once but lingers here. |
| `do-not-disturb` | `in` | `bool` | Whether do-not-disturb is on: banners are held back, except critical ones. Kept across restarts. |
| `do-not-disturb-leased` | `in` | `bool` | Whether a lease holds do-not-disturb: `lease-do-not-disturb` was called and neither `release-do-not-disturb`, its end, nor a `set-do-not-disturb` has ended it. |
| `has-do-not-disturb-lease-end` | `in` | `bool` | Whether the lease ends by itself: it was taken with a duration. |
| `do-not-disturb-lease-end` | `in` | `float` | When the lease ends, in seconds since the Unix epoch (`Clock.now`'s unit); meaningful while `has-do-not-disturb-lease-end`. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback dismiss(notification-id: int)` | command | Removes a notification, banner and history alike. |
| `callback dismiss-all()` | command | Removes every notification, banners and history alike. |
| `callback dismiss-group(notification-id: int)` | command | Removes every notification in the group of `notification-id` (the one `group-index` and `group-size` count), as `dismiss` does for one: each sender hears that the user dismissed it. Nothing happens for an unknown id. |
| `callback notify(summary: string, body: string, icon: string, urgency: NotificationUrgency)` | command | Posts a notification of the config's own: its `app-name` is `atria` and it has no actions. It pops up, expires and is held back by do-not-disturb as any other, and stays in the list after its banner expires. A critical one never expires. |
| `callback invoke(notification-id: int, action-id: string)` | command | Invokes the action `action-id` of notification `notification-id`; the notification goes unless the application keeps it. The application is sent an xdg-activation token for the window that called with it (`ActivationToken`, before `ActionInvoked`), which most applications raise their window with. Nothing happens when the notification doesn't offer the action. |
| `callback reply(notification-id: int, text: string)` | command | Sends `text` as the inline reply to `notification-id`. Nothing happens when it offers none. |
| `callback mark-seen()` | command | Ends every banner now showing, critical ones included, without closing any notification: call it when a notification centre closes, so what it showed doesn't pop up again. Banners that arrive afterwards show as usual. |
| `callback set-do-not-disturb(enabled: bool)` | setter | Turns do-not-disturb on or off. |
| `callback lease-do-not-disturb(enabled: bool, duration: duration)` | command | Turns do-not-disturb on or off (`enabled`) for `duration`, or until `release-do-not-disturb` when it is 0. When the lease ends, do-not-disturb goes back to what it was, unless it was set by `set-do-not-disturb` meanwhile: that ends the lease and wins. Taking a lease over a lease keeps the first one's value to go back to. The lease survives a restart of the shell, which resumes it. |
| `callback release-do-not-disturb()` | command | Ends the lease now; does nothing without one. |

## Use

```slint
import { Notifications } from "@atria/notifications.slint";
```

Shown in `examples/features/notifications`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 1 more.

How-to: [Override a setting for a while](../../how-to/leases.md), [Notification banners](../../how-to/notification-banners.md), [A notification centre](../../how-to/notification-centre.md).
