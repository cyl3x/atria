# A system tray

To show status icons with clicks, scrolling and the menu of an item in a popup:

```slint
import { LayerWindow, Logic } from "@atria/lib.slint";
import { Icons } from "@atria/icons.slint";
import { Tray, TrayIcon, TrayMenuEntryKind, TrayStatus, TrayWatcher } from "@atria/tray.slint";

// the shell hosts the tray while this window exists, whether or not the bar is shown
export component Host inherits Logic {
    TrayWatcher { }
}

// the theme's icon by name, else the application's pixels
component ItemIcon inherits Image {
    in property <TrayIcon> icon;
    property <image> named: root.icon.name != "" ? Icons.icon(root.icon.name, 22px) : root.icon.pixels;
    width: 22px;
    height: 22px;
    source: root.named.width > 0 ? root.named : root.icon.pixels;
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, right: true };
    background: #202020;

    property <string> menu-item;

    // an item that only offers its menu asks the window to show it
    callback tray-menu-requested(item-id: string);
    tray-menu-requested(item-id) => {
        root.menu-item = item-id;
        menu.show();
    }

    HorizontalLayout {
        padding: 3px;
        spacing: 3px;
        for item in Tray.items: Rectangle {
            width: 22px;
            ItemIcon {
                icon: item.status == TrayStatus.needs-attention && item.has-attention-icon ? item.attention-icon : item.icon;
            }
            TouchArea {
                pointer-event(event) => {
                    if event.kind != PointerEventKind.down { return; }
                    if event.button == PointerEventButton.left { Tray.activate(item.id, 0px, 0px); }
                    if event.button == PointerEventButton.middle { Tray.secondary-activate(item.id, 0px, 0px); }
                    if event.button == PointerEventButton.right {
                        if item.menu-offered {
                            root.menu-item = item.id;
                            menu.show();
                        } else {
                            Tray.context-menu(item.id, 0px, 0px);
                        }
                    }
                }
                scroll-event(event) => {
                    Tray.scroll(item.id, event.delta-y > 0 ? 1 : -1, Orientation.vertical);
                    accept
                }
            }
        }
    }

    // the menu is read already, while the bar reads the items
    menu := PopupWindow {
        y: parent.height;
        width: 200px;
        height: 240px;
        Rectangle { background: #303030; }
        VerticalLayout {
            for entry in Tray.menu(root.menu-item).entries: Rectangle {
                if entry.kind == TrayMenuEntryKind.separator: Rectangle { height: 1px; background: gray; }
                if entry.kind == TrayMenuEntryKind.standard: Text {
                    padding-left: entry.depth * 12px;
                    text: entry.label + (entry.submenu-offered ? " >" : "");
                    color: entry.enabled ? white : gray;
                    TouchArea {
                        enabled: entry.enabled;
                        clicked => {
                            if entry.submenu-offered {
                                Tray.menu-about-to-show(root.menu-item, entry.id);
                            } else {
                                Tray.menu-clicked(root.menu-item, entry.id);
                                menu.close();
                            }
                        }
                    }
                }
            }
        }
    }
}
```

**Adapting it**
- To get items, place `TrayWatcher {}` in a `Logic` window, so items register whether or not the bar is shown ([logic windows](logic-without-a-window.md)).
- To draw an icon, give `TrayIcon.name` to `Icons.icon(name, size)` and fall back to its `pixels`; for an item whose `status` is `needs-attention`, use `attention-icon`.
- To show a tooltip, use `tooltip-title` and `tooltip-text`.
- To react to clicks, call `Tray.activate(item-id, x, y)` (primary), `secondary-activate` (middle), `scroll(item-id, steps, orientation)` and `context-menu` for an item without a menu, with the item's position in the calling window (`self.absolute-position.x`, `.y`); the runtime adds the window's place on its output and the output's in the layout. A point from a normal window is off by the compositor's placement of that window, and a layer window's by another window's exclusive zone: the runtime knows neither. A call from a `PopupWindow` is also off by the popup's place in its window, since `absolute-position` stops at popups.
- To show an item's menu, declare `tray-menu-requested(item-id)` and open a popup that lists `Tray.menu(item-id).entries`; click one with `Tray.menu-clicked`, and call `Tray.menu-about-to-show` first for an entry with `submenu-offered`.

**Traps**
- `Tray.items` is empty without a watcher ([`activity-missing`](../lints.md#activity-missing)).
- Entries come depth first, with submenus right after their entry (`parent-id`, `depth`).

Reference: [`Tray`](../reference/library/Tray.md), [`TrayItem`](../reference/library/TrayItem.md), [`TrayMenu`](../reference/library/TrayMenu.md).
