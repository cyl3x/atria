# GreetdFailure

A struct of the `@atria` library, declared in `greetd.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { GreetdFailure } from "@atria/greetd.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`GreetdFailureReason`](GreetdFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
