# Icons

A global of the `@atria` library, declared in `icons.slint`.

Icons by name, as images. Names are looked up in the desktop's icon theme (GTK's, read once), or
in the theme a config names with `themed-icon`, falling back to `hicolor`. Files are `Images`'s.

Icons are loaded off the UI thread while a counting window asks for them.

## Queries

| Signature | Description |
|---|---|
| `pure callback themed-icon(name: string, theme: string, size: length) -> image` | An icon by name from the theme named `theme` (empty for GTK's), at `size` logical pixels, decoded at the pixels of the window that shows it; empty while it loads, and when there's none. A path or URL is no icon name: files are `Images`'s.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback icon(name: string, size: length) -> image` | An icon from the desktop's icon theme by name (`firefox`, `audio-volume-high-symbolic`), at `size` logical pixels, decoded at the pixels of the window that shows it; empty while it loads, and when there's none. A path or URL is no icon name: files are `Images`'s. `Icons.icon(name, 16px)`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback app-icon(app-id: string, size: length) -> image` | An application's icon from its id, such as a window's `app-id`, a notification's `desktop-entry` or an application entry's `id` (`firefox.desktop`), at `size` logical pixels, decoded at the pixels of the window that shows it: the `Icon` of its desktop entry (named after the id, also in lower case, else the one whose `StartupWMClass` is the id; an entry in a subdirectory has the id of its path with `/` turned into `-`), a theme name or a picture's path, else the id as an icon name; empty while it loads, and when there's none. `Icons.app-icon(window.app-id, 16pt)`, `Icons.app-icon(entry.id, 24px)`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback notification-icon(image-icon: string, icon: string, desktop-entry: string, size: length) -> image` | The icon a notification shows when it has no picture of its own: its `image-icon`, else its `icon`, else the icon of its `desktop-entry` as `app-icon` finds it, taking the next while one has none; empty while it loads, and when there's none. A picture the notification carries as pixels is its `image`, which the config shows first: `item.image.width > 0 ? item.image : Icons.notification-icon(item.image-icon, item.icon, item.desktop-entry, 40pt)`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback themed-app-icon(app-id: string, theme: string, size: length) -> image` | `app-icon` from the icon theme named `theme` (empty for GTK's): the icon of an application by its id, looked up in that theme, falling back to `hicolor`. `Icons.themed-app-icon(window.app-id, "Papirus", 16pt)`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback themed-notification-icon(image-icon: string, icon: string, desktop-entry: string, theme: string, size: length) -> image` | `notification-icon` from the icon theme named `theme` (empty for GTK's): the notification's `image-icon`, else its `icon`, else the icon of its `desktop-entry`, whichever the theme has first, and a path the notification names as it is. `Icons.themed-notification-icon( item.image-icon, item.icon, item.desktop-entry, "Papirus", 40pt)`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Use

```slint
import { Icons } from "@atria/icons.slint";
```

Shown in `examples/features/icons`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 4 more.

How-to: [A dock](../../how-to/dock.md), [Notification banners](../../how-to/notification-banners.md).
