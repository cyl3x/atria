# Tray

A global of the `@atria` library, declared in `tray.slint`.

The system tray, from the tray service: the session's status notifier items (KDE's
specification, and libappindicator's items such as nm-applet's) and their menus. The session's
tray is hosted only while a `Logic` window places `TrayWatcher {}`, and the items are empty
without one.

Icons: an icon's `name` is a name from the icon theme, which `Icons.icon` finds (a file's path
is no name: `Icons.icon` gives nothing for it); `pixels` is a picture: the one the application
sent, or one the service loaded from the icon file the name names or from the application's own
icon directory, to show when the name is empty or not found. Menus are read while a counting
window reads the items or calls `Tray.menu`: each application is asked to fill its menu in when
the reading starts and told nothing when it stops.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service runs; it doesn't while the session bus can't be reached with a `TrayWatcher` placed. The rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `items` | `in` | \[[`TrayItem`](TrayItem.md)\] | The items, in the order they appeared, keyed by `id`.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback menu(item-id: string) -> TrayMenu` | The menu of an item, its entries depth first. Every item's menu is kept current while a window reads `Tray.items` or calls this, so a popup that opens on a right click has the entries, and its size, in the frame it opens. `entries` is empty until the menu has been read, and for an item that offers no menu (`menu-offered` says which).<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state.<br><br>A counting window that calls this reads `items` too. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback activate(item-id: string, x: length, y: length)` | command | A primary click on an item, at the item's position in the calling window, as `absolute-position` gives it. The runtime knows neither where the compositor puts a normal window nor another window's exclusive zone: a point from a normal window is off by that placement, a layer window's by the zones that move it. A call from a `PopupWindow` is also off by the popup's place in its window, since `absolute-position` stops at popups. An item that only offers its menu (`menu-only`) isn't activated: see `tray-menu-requested`. |
| `callback secondary-activate(item-id: string, x: length, y: length)` | command | A middle click on an item, at a point of the calling window. |
| `callback scroll(item-id: string, steps: int, orientation: Orientation)` | command | Scrolling over an item, by steps, positive up or left, as `ClickArea.stepped` counts them. |
| `callback context-menu(item-id: string, x: length, y: length)` | command | Asks an item without a menu to show its own context menu, at a point of the calling window. |
| `callback menu-about-to-show(item-id: string, entry-id: int)` | command | Tells the application the submenu of entry `entry-id` is about to show, so it can fill it in. |
| `callback menu-clicked(item-id: string, entry-id: int)` | command | Clicks an entry of an open menu; menus are open while a window reads the items. |

## Events

A window gets an event by declaring its handler as a public callback.

| Handler | When |
|---|---|
| `tray-menu-requested(item-id: string)` | A primary click on an item that only offers its menu (`menu-only`), or that doesn't handle a click (libappindicator's), and has a menu: show it, in a popup that calls `Tray.menu` with the `item-id`. An item without a menu gets the context-menu call instead. It reaches the window whose `Tray.activate` caused it, which on a per-output bar is the bar that was clicked, not the one on the focused output. |

## Use

```slint
import { Tray } from "@atria/tray.slint";
```

Shown in `examples/features/tray`, `examples/cytria`, `examples/noctria`.

How-to: [A system tray](../../how-to/tray.md).
