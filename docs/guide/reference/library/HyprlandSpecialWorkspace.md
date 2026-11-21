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
| `monitor` | `string` | The monitor it is shown on; empty while it is hidden. |
| `windows` | \[[`HyprlandWindow`](HyprlandWindow.md)\] | Its windows, the most recently focused first. |
