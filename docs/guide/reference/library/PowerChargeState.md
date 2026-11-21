# PowerChargeState

An enum of the `@atria` library, declared in `power.slint`.

Whether a battery charges.

```slint
import { PowerChargeState } from "@atria/power.slint";
```

## Values

- `unknown`: UPower doesn't say.
- `charging`: Taking charge.
- `discharging`: Discharging: the device runs on it.
- `empty`: Out of charge.
- `full`: Fully charged.
- `pending-charge`: Plugged in, but not charging yet, as with a charge limit.
- `pending-discharge`: Plugged in, but about to discharge.
