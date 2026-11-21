# ExecFailure

A struct of the `@atria` library, declared in `exec.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { ExecFailure } from "@atria/exec.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`ExecFailureReason`](ExecFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
