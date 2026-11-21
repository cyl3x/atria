# HyprlandWindow

A struct of the `@atria` library, declared in `hyprland.slint`.

A window of a special workspace.

```slint
import { HyprlandWindow } from "@atria/hyprland.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The same id as in `Compositor.windows` and `Toplevels` (`stableId`). |
| `app-id` | `string` | The app id, or the X11 class; empty when it has neither. |
| `title` | `string` | Its title; empty when it has none. |
| `floating` | `bool` | Whether it floats. |
| `urgent` | `bool` | Whether it asks for attention. |
