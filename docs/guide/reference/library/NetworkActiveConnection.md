# NetworkActiveConnection

A struct of the `@atria` library, declared in `network.slint`.

A connection that is up, or on its way up or down.

```slint
import { NetworkActiveConnection } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its profile's UUID, which `Network.set-active` takes. |
| `name` | `string` | Its profile's name. |
| `kind` | [`NetworkConnectionKind`](NetworkConnectionKind.md) | What kind of connection it is. |
| `state` | [`NetworkActiveState`](NetworkActiveState.md) | Where it is in coming up or going down. |
| `default-route` | `bool` | Whether the internet's traffic goes through it. |
| `external` | `bool` | Whether something other than NetworkManager set it up, such as a container's bridge. |
| `device-ids` | \[`string`\] | The ids of the devices it's up on; for a VPN, its tunnel once it has one. |
