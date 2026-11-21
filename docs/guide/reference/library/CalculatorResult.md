# CalculatorResult

A struct of the `@atria` library, declared in `calculator.slint`.

The answer to an expression.

```slint
import { CalculatorResult } from "@atria/calculator.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `has-value` | `bool` | Whether the expression has a value: not a failure, and not a definition or an empty expression. |
| `value` | `string` | The value with its unit, such as `91.44 cm`; empty while `!has-value`. |
