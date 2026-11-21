# NetworkSecretAgent

A component of the `@atria` library, declared in `network.slint`.

Makes the shell NetworkManager's secret agent while it exists: a connection that needs a secret
NetworkManager doesn't hold shows in `Network.secret-requests`. Place it with the dialog that
shows them.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { NetworkSecretAgent } from "@atria/network.slint";
```
