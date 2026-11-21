# NetworkTraffic

A struct of the `@atria` library, declared in `network.slint`.

The traffic through one device over the last second.

```slint
import { NetworkTraffic } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `known` | `bool` | Whether the rates are measured: false until the second sample, a second after the first ask, and for a device the manager doesn't list. |
| `rx-bytes-per-second` | `float` | Bytes received per second over the last second. |
| `tx-bytes-per-second` | `float` | Bytes sent per second over the last second. |
