# CaptureFailure

A struct of the `@atria` library, declared in `capture.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { CaptureFailure } from "@atria/capture.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`CaptureFailureReason`](CaptureFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
