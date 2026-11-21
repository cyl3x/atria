# OutputFailure

A struct of the `@atria` library, declared in `outputs.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { OutputFailure } from "@atria/outputs.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`OutputFailureReason`](OutputFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
