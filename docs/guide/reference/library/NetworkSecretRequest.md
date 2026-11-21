# NetworkSecretRequest

A struct of the `@atria` library, declared in `network.slint`.

NetworkManager can't complete a connection without secrets and asks the user for them.

```slint
import { NetworkSecretRequest } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Counts up with every request, as text, across restarts of the service; the answering actions take it. |
| `connection` | [`NetworkConnectionRef`](NetworkConnectionRef.md) | The connection that needs the secrets: a Wi-Fi network's profile, an 802.1X connection, a `WireGuard` profile. |
| `setting` | `string` | NetworkManager's setting that holds them: `802-11-wireless-security`, `802-1x` or `wireguard`. |
| `reason` | [`NetworkSecretReason`](NetworkSecretReason.md) | Why they are asked. |
| `fields` | \[[`NetworkSecretField`](NetworkSecretField.md)\] | What to ask for, in the order to show it; never empty. |
