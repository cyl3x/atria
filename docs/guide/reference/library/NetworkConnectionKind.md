# NetworkConnectionKind

An enum of the `@atria` library, declared in `network.slint`.

What kind of connection a connection is.

```slint
import { NetworkConnectionKind } from "@atria/network.slint";
```

## Values

- `ethernet`: Wired Ethernet.
- `wifi`: Wi-Fi.
- `vpn`: A VPN through one of NetworkManager's VPN plugins, such as OpenVPN.
- `wireguard`: WireGuard.
- `other`: Anything else: bridges, tunnels, Bluetooth, mobile broadband.
