# PolkitFailure

A struct of the `@atria` library, declared in `polkit.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { PolkitFailure } from "@atria/polkit.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`PolkitFailureReason`](PolkitFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
