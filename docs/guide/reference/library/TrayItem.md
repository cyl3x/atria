# TrayItem

A struct of the `@atria` library, declared in `tray.slint`.

A tray item.

```slint
import { TrayItem } from "@atria/tray.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | What the actions name it by; stable while it's registered. |
| `app-id` | `string` | The application's own id for it, such as `nm-applet`; may be empty. |
| `category` | [`TrayCategory`](TrayCategory.md) | What the item is for. |
| `status` | [`TrayStatus`](TrayStatus.md) | How urgently the item wants to be seen. |
| `title` | `string` | Its name, such as `Network`; may be empty. |
| `tooltip-title` | `string` | Its tooltip's heading. |
| `tooltip-text` | `string` | Its tooltip's text, which may hold simple HTML (`<b>`, `<br>`). |
| `has-icon` | `bool` | Whether `icon` is known: it is meaningful only while this is true. |
| `icon` | [`TrayIcon`](TrayIcon.md) | Its icon; meaningful while `has-icon`. |
| `has-attention-icon` | `bool` | Whether `attention-icon` is known: it is meaningful only while this is true. |
| `attention-icon` | [`TrayIcon`](TrayIcon.md) | The icon to show while it needs attention; meaningful while `has-attention-icon`. |
| `has-overlay-icon` | `bool` | Whether `overlay-icon` is known: it is meaningful only while this is true. |
| `overlay-icon` | [`TrayIcon`](TrayIcon.md) | An icon to draw over the icon's corner, such as a badge; meaningful while `has-overlay-icon`. |
| `menu-offered` | `bool` | Whether it has a menu `Tray.menu` answers; without one, a right click is `Tray.context-menu`. |
| `menu-only` | `bool` | Whether it only offers its menu: `Tray.activate` opens the menu. |
