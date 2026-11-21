# NetworkSecretReason

An enum of the `@atria` library, declared in `network.slint`.

Why NetworkManager asks for a secret.

```slint
import { NetworkSecretReason } from "@atria/network.slint";
```

## Values

- `missing`: NetworkManager holds no secret for the connection: the profile leaves it to an agent, or has none yet.
- `rejected`: The last secret was refused, such as a wrong Wi-Fi password: ask again and say so.
