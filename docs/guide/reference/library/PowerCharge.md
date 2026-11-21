# PowerCharge

A struct of the `@atria` library, declared in `power.slint`.

A battery's charge, or the summary of the computer's batteries.

```slint
import { PowerCharge } from "@atria/power.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `level` | `float` | How full, 0 empty to 1 full. |
| `state` | [`PowerChargeState`](PowerChargeState.md) | Whether it charges, discharges or is full. |
| `has-time-to-empty` | `bool` | Whether `time-to-empty` is known: it is meaningful only while this is true. |
| `time-to-empty` | `duration` | UPower's estimate while discharging; meaningful while `has-time-to-empty`. |
| `has-time-to-full` | `bool` | Whether `time-to-full` is known: it is meaningful only while this is true. |
| `time-to-full` | `duration` | UPower's estimate while charging; meaningful while `has-time-to-full`. |
| `energy-rate` | `float` | The power the battery takes in while charging or gives out while discharging, in watts; 0 while UPower doesn't know. |
| `energy` | `float` | The energy in the battery now, in watt-hours; 0 while UPower doesn't know. |
| `energy-full` | `float` | The energy when full, in watt-hours; 0 while UPower doesn't know. |
| `health` | `float` | How much of its design capacity the battery still holds, 0 to 1: `energy-full` over the design's; 0 while either is unknown. |
| `icon-name` | `string` | The icon UPower picks for the level and state, such as `battery-good-charging-symbolic`: `Icons.icon` finds it. |
| `warning-level` | [`PowerWarningLevel`](PowerWarningLevel.md) | How low the battery is, by UPower's thresholds. |
