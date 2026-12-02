# NetworkSavedConnection

A struct of the `@atria` library, declared in `network.slint`.

A saved connection: what `Network.set-active` can start.

```slint
import { NetworkSavedConnection } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its UUID, which `Network.set-active` and `Network.forget` take. |
| `name` | `string` | Its name, such as the network's name. |
| `kind` | [`NetworkConnectionKind`](NetworkConnectionKind.md) | What kind of connection it is. |
| `autoconnect` | `bool` | Whether NetworkManager connects it on its own when it can. |
| `active` | `bool` | Whether its connection is up: an active connection with its UUID is `activated`. |
