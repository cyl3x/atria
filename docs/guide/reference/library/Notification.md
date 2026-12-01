# Notification

A struct of the `@atria` library, declared in `notifications.slint`.

A notification as the shell shows it.

```slint
import { Notification } from "@atria/notifications.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `int` | Stable while it exists, also when the application replaces its content. |
| `app-name` | `string` | The name of the application that sent it. |
| `icon` | `string` | The application's icon, an icon name or a file's path; empty for none. |
| `summary` | `string` | Its one-line title. |
| `body` | `string` | Plain text: the server announces no markup, so applications send none. |
| `actions` | \[[`NotificationAction`](NotificationAction.md)\] | The buttons, in the order the application sent them. |
| `urgency` | [`NotificationUrgency`](NotificationUrgency.md) | How much it asks for attention. |
| `time` | `float` | When it arrived or was last replaced, in seconds since the Unix epoch (`Clock.now`'s unit). |
| `image` | `image` | The picture it came with as pixels; empty when it has none, it's a name or file, or a cap closed the notification. |
| `image-icon` | `string` | The picture it came with as an icon name or file's path, for `Icons.notification-icon`; empty when it has none or it's pixels. |
| `reply-accepted` | `bool` | Whether the application takes a reply typed into the notification. |
| `reply-label` | `string` | The text of the reply's send button. |
| `reply-placeholder` | `string` | The placeholder text of the reply field. |
| `desktop-entry` | `string` | The application's desktop entry, such as `org.mozilla.firefox`; empty when unknown. |
| `has-progress` | `bool` | Whether `progress` is known. |
| `progress` | `float` | How far along the task it reports is, 0 to 1, such as a download or a volume change; meaningful only while `has-progress` is true. |
| `category` | `string` | What kind it is, as the application sent it, such as `im.received` or `device.added`; empty without one. |
| `group-index` | `int` | Where it stands among the notifications of its application, newest first: 0 for the newest. An application is its desktop entry, else its name, else none: notifications without either form one group. Lets a list show one entry per application without looking through the others. |
| `group-size` | `int` | How many notifications its application has in `Notifications.notifications`. |
| `banner` | `bool` | Whether it shows as a banner now: new, not yet expired or dismissed, and not held back by do-not-disturb. The notification stays open after its banner ends, with its actions. With `NotificationServer.max-banners` set, a banner past the limit is false while it waits for a slot, and true once it shows. |
| `leaving` | `bool` | Whether its banner has left and the row stays in `Notifications.banners` only for the linger a placed `NotificationLinger` asks for, so a banner can fade out; `banner` is false then. Always false in `Notifications.notifications`. |
| `own` | `bool` | Whether the shell itself posted it (`Notifications.notify`), not an application. Any application can send `atria` as its name, so a config that shows the shell's own messages differently, or trusts their text, goes by this. |
