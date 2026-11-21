# NotificationLinger

A component of the `@atria` library, declared in `notifications.slint`.

Keeps a banner that has left (expired, dismissed, closed by its application, seen) in `banners`
with `leaving` set for `duration`, so the banner can fade out; without one it goes at once. It
holds no banner back: `NotificationHold` is for current ones. Bind `duration` to the fade's:
`NotificationLinger { duration: Theme.animation-duration; }`.

It acts while it exists in a counting window. Elements in several windows are joined per
parameter.

```slint
import { NotificationLinger } from "@atria/notifications.slint";
```

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `duration` | `in` | `duration` | How long a banner that left stays. Elements in several windows join at the largest. |
