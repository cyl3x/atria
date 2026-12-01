# SystemCpu

A struct of the `@atria` library, declared in `system.slint`.

CPU usage over the last interval, as fractions of the time, 0 idle to 1 busy.

```slint
import { SystemCpu } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `total` | `float` | All CPUs together. |
| `cores` | \[`float`\] | Each CPU that was online through the interval, in the order of its number. |
| `history` | \[`float`\] | `total` of the last 60 samples at most, the oldest first and the current one last. It builds up while `cpu` is read and is empty again once it isn't, so a graph is only full if something has read it for a while. |
