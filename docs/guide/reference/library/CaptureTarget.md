# CaptureTarget

A struct of the `@atria` library, declared in `capture.slint`.

An output or a window.

```slint
import { CaptureTarget } from "@atria/capture.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `kind` | [`CaptureKind`](CaptureKind.md) | Whether the target is an output or a window. |
| `id` | `string` | The output's name, or the window's `Toplevels` id. |
