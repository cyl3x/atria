# Notification banners

The shell as the notification server, and banners that show while any exist.

```slint
import { Layer, LayerWindow, Logic } from "@atria/lib.slint";
import { Icons } from "@atria/icons.slint";
import { Notifications, NotificationHold, NotificationLinger, NotificationServer } from "@atria/notifications.slint";

// the shell is the desktop's notification server while this window exists
export component Servers inherits Logic {
    NotificationServer { }
}

export component Banners inherits LayerWindow {
    namespace: "banners";
    layer: Layer.overlay;
    anchors: { top: true, right: true };
    margins: { top: 36px, right: 6px };
    starts-hidden: true;
    shown-while: Notifications.banners.length > 0;
    width: 320px;
    height: 400px;

    // a banner that left stays for the fade
    NotificationLinger { duration: 200ms; }

    VerticalLayout {
        alignment: start;
        spacing: 6px;
        for notification in Notifications.banners: Rectangle {
            height: 56px;
            background: #303030;
            border-radius: 6pt;
            opacity: notification.leaving ? 0 : 1;
            animate opacity { duration: 200ms; }
            HorizontalLayout {
                padding: 6px;
                spacing: 6px;
                Image {
                    width: 32px;
                    source: notification.image.width > 0
                        ? notification.image
                        : Icons.notification-icon(notification.image-icon, notification.icon, notification.desktop-entry, 32px);
                }
                VerticalLayout {
                    Text { text: notification.summary; color: white; overflow: elide; }
                    Text { text: notification.body; color: #bbbbbb; overflow: elide; }
                }
            }
            // a banner under the pointer does not expire
            if touch.has-hover: NotificationHold { }
            touch := TouchArea {
                // `default` is the notification's own click
                clicked => { Notifications.invoke(notification.id, "default"); }
            }
        }
    }
}
```

- **The server** owns `org.freedesktop.Notifications` while `NotificationServer {}` exists in a counting window. Place it in a `Logic` window ([a window-less logic](logic-without-a-window.md)): an `if` in a hidden layer window does not update, and [`activity-outside-logic`](../lints.md#activity-outside-logic) says so. Without it no application's notification arrives. `Notifications.serving` is false while another server holds the name.
- **`Notifications.banners`** is the notifications that show now, newest first; `Notifications.notifications` is the history, banners and others alike. `shown-while: Notifications.banners.length > 0` shows the window while any exist.
- **Do-not-disturb** holds banners back except critical ones: `Notifications.set-do-not-disturb(enabled)`, or a temporary one with a [lease](leases.md).
- **`NotificationHold`** keeps banners from expiring while it exists (a banner under the pointer, as above; a panel that covers them); each gets the time it had left when it goes, at least two seconds.
- **`NotificationLinger`** keeps a banner that left in the list with `leaving` set for `duration`, so it can fade out. Bind `duration` to the fade.
- **Actions.** `Notifications.invoke(id, action-id)` runs one of `notification.actions`; `default` is the notification's own click. `dismiss(id)` removes one, `reply(id, text)` sends an inline reply when `reply-accepted`.
- **Icons.** An application sends pixels (`image`), an icon name or a path: `Icons.notification-icon(image-icon, icon, desktop-entry, size)` finds the picture for the three.
- **The shell's own messages** (`Notifications.notify(summary, body, icon, urgency)`) have `own: true`, so a config can tell them from an application's.

Reference: [`Notifications`](../reference/library/Notifications.md), [`NotificationServer`](../reference/library/NotificationServer.md), [`Icons`](../reference/library/Icons.md); see also [a notification centre](notification-centre.md).
