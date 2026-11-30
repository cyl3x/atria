# Sway

A global of the `@atria` library, declared in `sway.slint`.

What only sway has: the outputs, the scratchpad, the binding mode, raw commands. A config that
imports `Sway` is sway-specific; windows and workspaces are `Compositor`'s.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches sway; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `outputs` | `in` | \[[`SwayOutput`](SwayOutput.md)\] | The outputs in sway's order, disabled ones included. Rows keep their place by `id`. |
| `scratchpad` | `in` | \[[`SwayWindow`](SwayWindow.md)\] | The windows that belong to the scratchpad: the hidden ones first, then those shown on a workspace. Rows keep their place by `id`.<br><br>Kept current only while a counting window reads it. |
| `mode` | `in` | `string` | The binding mode sway is in, such as `resize`; empty in the default mode, which is not a legal mode name. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback run(command: string)` | command | Runs a sway command, such as `mode resize`. |
| `callback refresh()` | command | Reads sway's tree, workspaces and outputs again. sway sends no event when a layer surface's exclusive zone changes the workspaces' rectangles. The shell reads again by itself when the zone of one of its own windows takes effect, so a config calls this only for the zones of other programs' surfaces. |

## Use

```slint
import { Sway } from "@atria/sway.slint";
```

Shown in `examples/features/sway`, `examples/cytria`, `examples/noctria`.

How-to: [Blur behind a window](../../how-to/blur.md).
