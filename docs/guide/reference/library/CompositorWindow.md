# CompositorWindow

A struct of the `@atria` library, declared in `compositor.slint`.

A window.

```slint
import { CompositorWindow } from "@atria/compositor.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The window's `ext-foreign-toplevel-list` identifier, so it equals `CaptureWindow.id` and is what `Capture` takes. A window the compositor gives none has the compositor's own id, prefixed (`sway:` on sway) so that it never equals a `CaptureWindow.id`. Stable while the window exists, except where only `wlr-foreign-toplevel-management` lists windows: the protocols make an id up there (`wlr-N`), which changes when the windows are bound again (a window that reads `Capture.windows` or `Compositor.windows` keeps them bound). |
| `app-id` | `string` | The app id, or the X11 class; empty when it has neither. |
| `title` | `string` | Its title; empty when it has none. |
| `workspace-id` | `string` | The id of its workspace. |
| `has-workspace-index` | `bool` | Whether it has a workspace: `workspace-index` is meaningful while it does. |
| `workspace-index` | `int` | Its workspace's index in `Compositor.workspaces`. |
| `output` | `string` | The name of its workspace's output, as `Screen.name` holds it; from the protocols, the first output the window entered. |
| `focused` | `bool` | Whether it has the seat's focus. |
| `urgent` | `bool` | Whether it asks for attention. |
| `floating` | `bool` | Whether it floats. |
| `fullscreen` | `bool` | Whether it is fullscreen itself; always false on niri, which doesn't say. |
| `minimized` | `bool` | Whether it is minimized; always false where the compositor has no minimize (sway, Hyprland and niri). |
| `group` | `string` | Its tab group: the windows of one tabbed or stacked container share it, so the box of the front tab can stand for them. A window outside one has a group of its own. |
| `x` | `length` | The left edge of its box in logical pixels, relative to its workspace's origin. Floating and fullscreen windows can reach beyond the workspace's rectangle. |
| `y` | `length` | The top edge of its box, as `x`. |
| `width` | `length` | The width of its box in logical pixels. |
| `height` | `length` | The height of its box in logical pixels. |
| `visible` | `bool` | Whether it is drawn on its workspace: not behind the front tab of a tabbed or stacked container, not hidden by a fullscreen window. |
| `z` | `int` | Its place in its workspace's stacking order, 0 at the bottom: the tiled windows in tree order, then the floating ones as the compositor stacks them. A Slint `z:` takes it. |
| `own` | `bool` | Whether it is one of the shell's own windows, a `NormalWindow` of the config: the window's process is the shell's, which a client can't claim. A switcher or a dock leaves such windows out with `Lists.equals("own", "false")`. Always false from the protocols, which know no process. |
