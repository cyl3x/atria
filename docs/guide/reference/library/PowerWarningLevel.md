# PowerWarningLevel

An enum of the `@atria` library, declared in `power.slint`.

How low a battery is, by UPower's thresholds: what to warn about.

```slint
import { PowerWarningLevel } from "@atria/power.slint";
```

## Values

- `none`: No warning.
- `discharging`: A UPS runs on battery.
- `low`: Low.
- `critical`: Critically low.
- `action`: So low that UPower is about to hibernate or power off.
