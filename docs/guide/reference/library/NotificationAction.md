# NotificationAction

A struct of the `@atria` library, declared in `notifications.slint`.

A button of a notification: invoking it tells the application `id`.

```slint
import { NotificationAction } from "@atria/notifications.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The application's key for the action; `default` is the notification's own click. |
| `label` | `string` | The text of the button. |
