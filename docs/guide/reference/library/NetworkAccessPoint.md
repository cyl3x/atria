# NetworkAccessPoint

A struct of the `@atria` library, declared in `network.slint`.

A Wi-Fi network as one Wi-Fi device sees it: the strongest access point of its name, or the one
the device is connected to.

```slint
import { NetworkAccessPoint } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Unique in `Network.access-points`: the device and the network's name. |
| `device-id` | `string` | The id of the Wi-Fi device that sees it, such as `wlan0`. |
| `ssid` | `string` | The network's name. |
| `strength` | `float` | Signal strength, 0 to 1. |
| `security` | [`NetworkSecurity`](NetworkSecurity.md) | How it is secured. |
| `band` | [`NetworkBand`](NetworkBand.md) | The frequency band it uses. |
| `active` | `bool` | Whether the device is connected to it. |
| `saved` | `bool` | Whether a connection for its name and security is saved, so joining needs no password. |
