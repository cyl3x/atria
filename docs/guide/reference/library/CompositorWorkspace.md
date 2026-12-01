# CompositorWorkspace

A struct of the `@atria` library, declared in `compositor.slint`.

A workspace.

```slint
import { CompositorWorkspace } from "@atria/compositor.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | What `Compositor.activate-workspace` takes and `CompositorWindow.workspace-id` holds: its name on sway; on Hyprland its number as text, or `name:NAME` for a workspace that has only a name; on niri its own id as text, which stays when workspaces are reordered; from the protocols the `ext-workspace` id, or a made-up `ws-N` while it sends none. |
| `name` | `string` | Its name, such as `1` or `2: web`; the same as `id` on sway. |
| `has-number` | `bool` | Whether its name starts with a number (from the protocols: whether it has a coordinate): `number` is meaningful while it does. |
| `number` | `int` | The number its name starts with; from the protocols, the first `ext-workspace` coordinate, which may count from 0. |
| `output` | `string` | The name of its output, as `Screen.name` holds it. |
| `focused` | `bool` | Whether it has the seat's focus. |
| `visible` | `bool` | Whether its output shows it. |
| `urgent` | `bool` | Whether one of its windows is urgent. |
| `x` | `length` | The left edge of its area in logical pixels, relative to its output's top left: a window's `x` adds to it to give the window's place on the output. |
| `y` | `length` | The top edge of its area, as `x`. |
| `width` | `length` | The width of its area in logical pixels, without the space bars take: the scale of its windows' boxes. On niri and from the protocols, the whole output. |
| `height` | `length` | The height of its area in logical pixels. |
