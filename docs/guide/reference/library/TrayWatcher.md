# TrayWatcher

A component of the `@atria` library, declared in `tray.slint`.

Makes the shell the session's tray host while it exists: it owns `org.kde.StatusNotifierWatcher`
(or registers with the watcher that does) and follows the items, also while every bar is hidden.
Without one `Tray.items` is empty and no application's item registers.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { TrayWatcher } from "@atria/tray.slint";
```
