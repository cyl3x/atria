# NetworkPrimary

A struct of the `@atria` library, declared in `network.slint`.

The connection the internet is reached through: the one a bar shows. With a VPN up, it's the
connection the VPN runs over. A struct of its own rather than a `NetworkActiveConnection`
because NetworkManager's primary connection comes with its access point and its device.

```slint
import { NetworkPrimary } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its profile's UUID, as in `Network.active-connections` and `Network.saved-connections`. |
| `name` | `string` | Its profile's name. |
| `kind` | [`NetworkConnectionKind`](NetworkConnectionKind.md) | What kind of connection it is. |
| `has-device-id` | `bool` | Whether NetworkManager names the device it runs on. |
| `device-id` | `string` | The id of the device it runs on; meaningful while `has-device-id`. |
| `has-access-point` | `bool` | Whether `access-point` is known: it is meaningful only while this is true. |
| `access-point` | [`NetworkAccessPoint`](NetworkAccessPoint.md) | For Wi-Fi, the network; meaningful while `has-access-point`. |
