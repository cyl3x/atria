# A notification centre

The history, do-not-disturb and clear all.

```slint
import { KeyboardFocus, Layer, LayerWindow } from "@atria/lib.slint";
import { ListView } from "std-widgets.slint";
import { Notifications } from "@atria/notifications.slint";

export component Centre inherits LayerWindow {
    namespace: "notification-centre";
    layer: Layer.overlay;
    anchors: { top: true, right: true, bottom: true };
    margins: { top: 36px, right: 6px, bottom: 6px };
    starts-hidden: true;
    escape-hides: true;
    keyboard-focus: KeyboardFocus.on-click;
    width: 340px;
    background: #202020;

    // banners that were showing don't pop up again
    callback hidden();
    hidden => { Notifications.mark-seen(); }

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        HorizontalLayout {
            spacing: 6pt;
            Text {
                text: Notifications.do-not-disturb ? @tr("do not disturb: on") : @tr("do not disturb: off");
                color: white;
                horizontal-stretch: 1;
                TouchArea { clicked => { Notifications.set-do-not-disturb(!Notifications.do-not-disturb); } }
            }
            Text { text: @tr("clear all"); color: white; TouchArea { clicked => { Notifications.dismiss-all(); } } }
        }
        if Notifications.notifications.length == 0: Text { text: @tr("no notifications"); color: #bbbbbb; }
        ListView {
            for notification in Notifications.notifications: Rectangle {
                height: 48px;
                background: #303030;
                border-radius: 6pt;
                VerticalLayout {
                    Text { text: notification.app-name + ": " + notification.summary; color: white; overflow: elide; }
                    Text { text: notification.body; color: #bbbbbb; overflow: elide; }
                }
                TouchArea { clicked => { Notifications.dismiss(notification.id); } }
            }
        }
    }
}
```

- **The history** is `Notifications.notifications`, newest first, keyed by `id`. A row's `group-index` and `group-size` say where it stands among its application's, for a list with one entry per application; `dismiss-group(id)` removes the group.
- **`mark-seen()`** ends every banner now showing without closing a notification; call it when the centre closes so what it showed does not pop up again.
- **Do-not-disturb** is `Notifications.do-not-disturb` and `set-do-not-disturb(enabled)`. A timed one is a [lease](leases.md): `lease-do-not-disturb(true, 3600s)`, with `do-not-disturb-lease-end` for a countdown.
- **The list is a model changed in place**, so a `for` keeps the components of the rows that remain and a dismissed row leaves without redrawing the others. The list is a `ListView`, which builds only the visible rows ([a list from a service](service-list.md)).
- **The server** that receives the notifications is placed in a `Logic` window: [notification banners](notification-banners.md).

Reference: [`Notifications`](../reference/library/Notifications.md).
