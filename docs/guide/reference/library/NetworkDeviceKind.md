# NetworkDeviceKind

An enum of the `@atria` library, declared in `network.slint`.

What kind of network device a device is.

```slint
import { NetworkDeviceKind } from "@atria/network.slint";
```

## Values

- `ethernet`: Wired Ethernet.
- `wifi`: Wi-Fi.
- `wireguard`: A WireGuard tunnel.
- `other`: Anything else: bridges, tunnels, virtual Ethernet, modems, Bluetooth.
