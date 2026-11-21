# GammaOutput

A struct of the `@atria` library, declared in `gamma.slint`.

One output and the tint it has.

```slint
import { GammaOutput } from "@atria/gamma.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The output's name, such as `DP-1`; the same as `OutputHead.id`. |
| `active` | `bool` | Whether the shell holds the output's gamma with a tint on it. False for an output without a tint, and for one that another client took. |
| `temperature` | `int` | The colour temperature in kelvin; 6500 while the output isn't `active`. |
| `brightness` | `float` | The brightness factor, 0.1 to 1; 1 while the output isn't `active`. |
