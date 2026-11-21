# TrayMenuEntry

A struct of the `@atria` library, declared in `tray.slint`.

An entry of a menu. Submenus are in the same list, right after their entry: show the entries
whose `parent-id` is the submenu's, or indent by `depth`.

```slint
import { TrayMenuEntry } from "@atria/tray.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `int` | What `Tray.menu-clicked` takes; 0 is the menu itself. |
| `parent-id` | `int` | The entry whose submenu it's in; 0 at the top level. dbusmenu's own root id stands for none here: it is never an entry's id, so there is no `has-parent`. |
| `depth` | `int` | How deep it's nested: 0 at the top level. |
| `kind` | [`TrayMenuEntryKind`](TrayMenuEntryKind.md) | Whether the entry has a label or is a separator. |
| `label` | `string` | Its text; empty for a separator. |
| `enabled` | `bool` | Whether it can be clicked; show a disabled one greyed out. |
| `toggle` | [`TrayToggle`](TrayToggle.md) | Whether the entry is a check box or a radio button. |
| `toggle-state` | [`TrayToggleState`](TrayToggleState.md) | The check box's or radio button's state; meaningful unless `toggle` is `none`. |
| `has-icon` | `bool` | Whether `icon` is known: it is meaningful only while this is true. |
| `icon` | [`TrayIcon`](TrayIcon.md) | Its icon; meaningful while `has-icon`. |
| `submenu-offered` | `bool` | Whether it opens a submenu, whose entries may arrive only after `Tray.menu-about-to-show`. |
