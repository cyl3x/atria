# GammaLease

A component of the `@atria` library, declared in `gamma.slint`.

Tints every output without a tint of its own while it exists.

It holds also while every bar is hidden: a dimmed screen must not light up behind a fullscreen
window. When it goes, the tint all outputs had comes back: the one `set-all` gave, or none.
Elements that disagree give the warmest and dimmest of their values.

It acts while it exists in a counting window. Elements in several windows are joined per
parameter.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { GammaLease } from "@atria/gamma.slint";
```

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `temperature` | `in` | `int` | `6500` | The colour temperature in kelvin, 1000 to 10000 (6500 is neutral, lower is warmer); values outside are brought in. Elements in several windows join at the smallest. |
| `brightness` | `in` | `float` | `1` | The brightness factor, 0.1 to 1; values outside are brought in. Elements in several windows join at the smallest. |
