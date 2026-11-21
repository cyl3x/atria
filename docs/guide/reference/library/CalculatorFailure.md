# CalculatorFailure

A struct of the `@atria` library, declared in `calculator.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { CalculatorFailure } from "@atria/calculator.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`CalculatorFailureReason`](CalculatorFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
