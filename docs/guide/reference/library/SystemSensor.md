# SystemSensor

A struct of the `@atria` library, declared in `system.slint`.

A sensor, as one selector of `System.sensors` matched it.

```slint
import { SystemSensor } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Identifies the row: the device and label. |
| `device` | `string` | The hwmon device, such as `coretemp`, `k10temp`, `nvme`, or `amdgpu`. |
| `label` | `string` | The sensor's label, such as `Package id 0` or `Composite`; `temp1` and so on without one. |
| `value` | `float` | The reading, in °C. |
| `has-critical` | `bool` | Whether `critical` is known: it is meaningful only while this is true. |
| `critical` | `float` | The critical value, in °C, the device reports; meaningful while `has-critical`. |
