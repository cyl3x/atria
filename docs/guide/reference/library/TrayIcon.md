# TrayIcon

A struct of the `@atria` library, declared in `tray.slint`.

An icon as the application gives it, of an item or of a menu entry.

```slint
import { TrayIcon } from "@atria/tray.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `name` | `string` | A name from the icon theme, or a file's path; empty when the application sends only pixels. |
| `pixels` | `image` | A picture: the one the application sent, or for an item one the service loaded from the file the name names; empty when there is none. A lookup that tries the name in the icon theme first shows the theme's icon for a name both have. |
