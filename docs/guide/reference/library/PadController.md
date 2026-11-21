# PadController

A struct of the `@atria` library, declared in `pad.slint`.

A connected game controller.

```slint
import { PadController } from "@atria/pad.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `int` | Its id for this run of the service; a controller connected again gets a new one. |
| `name` | `string` | The name its driver gives it, such as `Sony Interactive Entertainment DualSense Wireless Controller`. |
| `layout` | [`PadLayout`](PadLayout.md) | Whose labels its buttons carry. |
