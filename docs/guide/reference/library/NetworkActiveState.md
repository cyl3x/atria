# NetworkActiveState

An enum of the `@atria` library, declared in `network.slint`.

How far an active connection is up.

```slint
import { NetworkActiveState } from "@atria/network.slint";
```

## Values

- `unknown`: NetworkManager doesn't say.
- `activating`: Being set up.
- `activated`: Up.
- `deactivating`: Being taken down.
- `deactivated`: Down; it leaves the list shortly.
