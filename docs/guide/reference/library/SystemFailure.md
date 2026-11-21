# SystemFailure

A struct of the `@atria` library, declared in `system.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { SystemFailure } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`SystemFailureReason`](SystemFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
