# NetworkGlobalState

An enum of the `@atria` library, declared in `network.slint`.

How connected the computer is, over all its devices.

```slint
import { NetworkGlobalState } from "@atria/network.slint";
```

## Values

- `unknown`: NetworkManager doesn't say.
- `asleep`: Networking is switched off.
- `disconnected`: No connection is up.
- `disconnecting`: The connections are being taken down.
- `connecting`: A connection is being set up.
- `connected-local`: Connected to this computer only.
- `connected-site`: Connected to the local network, but not to the internet.
- `connected-global`: Connected to the internet.
