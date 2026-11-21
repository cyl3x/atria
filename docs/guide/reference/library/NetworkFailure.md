# NetworkFailure

A struct of the `@atria` library, declared in `network.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { NetworkFailure } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`NetworkFailureReason`](NetworkFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
