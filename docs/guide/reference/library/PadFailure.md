# PadFailure

A struct of the `@atria` library, declared in `pad.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { PadFailure } from "@atria/pad.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`PadFailureReason`](PadFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
