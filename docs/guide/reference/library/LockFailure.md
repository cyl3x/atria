# LockFailure

A struct of the `@atria` library, declared in `lock.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { LockFailure } from "@atria/lock.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`LockFailureReason`](LockFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
