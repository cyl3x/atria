# Toplevel

A struct of the `@atria` library, declared in `toplevels.slint`.

One window.

```slint
import { Toplevel } from "@atria/toplevels.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The window's identifier: unchanged while the window exists, never reused. Not sway's container id (that is `SwayWindow.id`). |
| `app-id` | `string` | The application's id; empty when the window has none. |
| `title` | `string` | Its title. |
| `has-output` | `bool` | Whether `output` is known. Only compositors with `wlr-foreign-toplevel-management` say. |
| `output` | `string` | The name of the output the window is on, such as `HDMI-A-1`. |
| `activated` | `bool` | Whether the window has the keyboard focus. |
| `fullscreen` | `bool` | Whether it is fullscreen. |
| `maximized` | `bool` | Whether it is maximized. |
| `minimized` | `bool` | Whether it is minimized. |
| `controllable` | `bool` | Whether the actions reach the window. False where the compositor only lists windows, and for a window it lists before it offers control; the state fields stay at false then. |
