# CalculatorAttempt

A struct of the `@atria` library, declared in `calculator.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { CalculatorAttempt } from "@atria/calculator.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`CalculatorFailure`](CalculatorFailure.md) | Why it failed, while `status` is `failed`. |
