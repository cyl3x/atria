# CaptureWindow

A struct of the `@atria` library, declared in `capture.slint`.

A window a capture can target.

```slint
import { CaptureWindow } from "@atria/capture.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | What `CaptureTarget.id` takes, and what the portal takes for a window: the window's `ext-foreign-toplevel-list` identifier, unchanged while the window exists. |
| `app-id` | `string` | The application's id; empty when the window has none. |
| `title` | `string` | Its title. |
