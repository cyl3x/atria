# NetworkSecretField

A struct of the `@atria` library, declared in `network.slint`.

One value a request for secrets asks the user for.

```slint
import { NetworkSecretField } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | NetworkManager's name for the value, such as `psk`, `wep-key0` or `password`: the key to map a translated label from. A `WireGuard` request has `private-key` and, for a peer's pre-shared key, `peers.<public key>.preshared-key`. |
| `label` | `string` | What to call it, in English, such as `Password`, `Private key password`, `Private key` or `Pre-shared key (aGVsbG8g…)`, a peer's, with the first 8 characters of its public key. Map a peer's by its `peers.` prefix and `.preshared-key` suffix. |
| `secret` | `bool` | Whether the value is hidden as it is typed; true for every field of the supported settings. |
