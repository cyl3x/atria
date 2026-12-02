# Output

A struct of the `@atria` library, declared in `outputs.slint`.

One output, switched on or not.

```slint
import { Output } from "@atria/outputs.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The output's name, such as `DP-1`; the same as `Screen.name` of a window on it. |
| `description` | `string` | A description to show a person; empty when the compositor sends none. |
| `make` | `string` | The manufacturer; empty when unknown. |
| `model` | `string` | The model; empty when unknown. |
| `serial` | `string` | The serial number; empty when unknown. |
| `enabled` | `bool` | Whether the output is on. The fields below are meaningless while it isn't. |
| `modes` | \[[`OutputMode`](OutputMode.md)\] | The modes the output supports, in the compositor's order. A virtual output may list a single mode with a refresh of 0, or none. |
| `has-current-mode-id` | `bool` | Whether `current-mode-id` is known: the output is on and has modes. |
| `current-mode-id` | `string` | The `id` of the mode in use. |
| `x` | `length` | The left edge in the compositor's logical pixel space. |
| `y` | `length` | The top edge in logical pixels. |
| `width` | `length` | Width in logical pixels (after scale and rotation). |
| `height` | `length` | Height in logical pixels. |
| `scale` | `float` | Physical pixels per logical pixel, such as 1.5. |
| `transform` | [`OutputTransform`](OutputTransform.md) | How the output is rotated and flipped. |
| `has-adaptive-sync` | `bool` | Whether `adaptive-sync` is known: the compositor says. |
| `adaptive-sync` | `bool` | Whether adaptive sync (variable refresh rate) is on. |
