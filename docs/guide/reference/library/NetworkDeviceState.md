# NetworkDeviceState

An enum of the `@atria` library, declared in `network.slint`.

How far a device is connected.

```slint
import { NetworkDeviceState } from "@atria/network.slint";
```

## Values

- `unknown`: NetworkManager doesn't say.
- `unmanaged`: NetworkManager leaves it alone: something else configures it, or nothing does.
- `unavailable`: It can't be used: no cable, Wi-Fi switched off, firmware missing.
- `disconnected`: It could connect, but isn't connected.
- `connecting`: Connecting: preparing, configuring, getting addresses.
- `needs-auth`: Connecting, and waiting for a secret such as a Wi-Fi password.
- `connected`: Connected.
- `disconnecting`: Being disconnected.
- `failed`: The last attempt to connect failed.
