# PinentryFailure

A struct of the `@atria` library, declared in `pinentry.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { PinentryFailure } from "@atria/pinentry.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`PinentryFailureReason`](PinentryFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
