# HyprlandSpecialWorkspace

A struct of the `@atria` library, declared in `hyprland.slint`.

A special workspace: windows Hyprland shows over a monitor's workspace on request, such as a
scratchpad.

```slint
import { HyprlandSpecialWorkspace } from "@atria/hyprland.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its name without `special:`, such as `scratch`. |
| `output` | `string` | The output it is shown on; empty while it is hidden. |
| `shown` | `bool` | Whether an output shows it. |
| `windows` | \[[`HyprlandWindow`](HyprlandWindow.md)\] | Its windows, the most recently focused first. |
