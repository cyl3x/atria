# NetworkDevice

A struct of the `@atria` library, declared in `network.slint`.

A network device, such as a Wi-Fi card or an Ethernet port.

```slint
import { NetworkDevice } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its interface name, such as `wlan0`, which the actions take. |
| `kind` | [`NetworkDeviceKind`](NetworkDeviceKind.md) | What kind of device it is. |
| `state` | [`NetworkDeviceState`](NetworkDeviceState.md) | Where it is in connecting. |
| `has-link-speed` | `bool` | Whether `link-speed` is known: a wired device with a cable. |
| `link-speed` | `int` | For a wired device, the link speed in Mb/s; meaningful while `has-link-speed`. |
| `ipv4` | \[[`NetworkAddress`](NetworkAddress.md)\] | Its IPv4 addresses. |
| `ipv6` | \[[`NetworkAddress`](NetworkAddress.md)\] | Its IPv6 addresses, link-local ones included. |
| `hw-address` | `string` | Its MAC address, such as `AA:BB:CC:DD:EE:FF`; empty where it has none. |
| `ipv4-gateway` | `string` | The IPv4 gateway; empty without one. |
| `ipv6-gateway` | `string` | The IPv6 gateway; empty without one. |
| `dns` | \[`string`\] | The DNS servers it uses, IPv4 ones first. |
| `has-connection` | `bool` | Whether `connection` is known: it is meaningful only while this is true. |
| `connection` | [`NetworkConnectionRef`](NetworkConnectionRef.md) | The connection up on it; meaningful while `has-connection`. |
| `has-access-point` | `bool` | Whether `access-point` is known: it is meaningful only while this is true. |
| `access-point` | [`NetworkAccessPoint`](NetworkAccessPoint.md) | For Wi-Fi, the network it's connected to; meaningful while `has-access-point`. |
