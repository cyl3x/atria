# SwayOutput

A struct of the `@atria` library, declared in `sway.slint`.

An output (a monitor). Non-desktop outputs, such as VR headsets, aren't listed.

```slint
import { SwayOutput } from "@atria/sway.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The connector's name, such as `eDP-1`. |
| `make` | `string` | The manufacturer as the monitor reports it; `Unknown` when it doesn't. |
| `model` | `string` | The model as the monitor reports it; `Unknown` when it doesn't. |
| `serial` | `string` | The serial number as the monitor reports it; `Unknown` when it doesn't. |
| `active` | `bool` | Whether it is enabled. |
| `powered` | `bool` | Whether it's powered on; sway can power an enabled output off. |
| `focused` | `bool` | Whether it has the seat's focus. |
| `x` | `int` | The left edge of its logical rectangle in the layout. |
| `y` | `int` | The top edge of its logical rectangle in the layout. |
| `width` | `int` | The width of its logical rectangle. |
| `height` | `int` | The height of its logical rectangle. |
| `scale` | `float` | Its scale; 1 for a disabled output. |
| `mode` | [`SwayMode`](SwayMode.md) | Its current mode; all zero for a disabled output. |
| `rotation` | `int` | Its rotation in degrees as sway's `transform` names it: 0, 90, 180, or 270. |
| `flipped` | `bool` | Whether sway's `transform` flips it. |
| `has-current-workspace-id` | `bool` | Whether it shows a workspace; `current-workspace-id` is meaningful while it does. |
| `current-workspace-id` | `string` | The id of the workspace shown on it. |
