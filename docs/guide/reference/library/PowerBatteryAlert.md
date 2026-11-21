# PowerBatteryAlert

A component of the `@atria` library, declared in `power.slint`.

Warns about a low battery while it exists: the `power-battery-low` handlers of the windows are
called for these levels, also while every bar is hidden.

It acts while it exists in a counting window. Elements in several windows are joined per
parameter.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { PowerBatteryAlert } from "@atria/power.slint";
```

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `levels` | `in` | \[`float`\] | The charges, as fractions from 0 to 1, to warn at; the service warns for the union of every element's list. Elements in several windows join into one list, each value once. |
