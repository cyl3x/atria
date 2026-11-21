# NetworkAddress

A struct of the `@atria` library, declared in `network.slint`.

An IP address with its prefix length, such as `192.168.1.20` and 24.

```slint
import { NetworkAddress } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `address` | `string` | The address as text. |
| `prefix` | `int` | Up to 32 for IPv4, up to 128 for IPv6. |
