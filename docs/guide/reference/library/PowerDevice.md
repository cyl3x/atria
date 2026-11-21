# PowerDevice

A struct of the `@atria` library, declared in `power.slint`.

A device with a battery: the computer's own, a UPS, or a peripheral such as a mouse.

```slint
import { PowerDevice } from "@atria/power.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | UPower's object path; stable while the device stays. |
| `kind` | [`PowerDeviceKind`](PowerDeviceKind.md) | What the device is. |
| `model` | `string` | Its model: a battery's model number, a peripheral's product name; may be empty. |
| `charge` | [`PowerCharge`](PowerCharge.md) | Its charge. |
