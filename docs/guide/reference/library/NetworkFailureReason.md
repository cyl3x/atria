# NetworkFailureReason

An enum of the `@atria` library, declared in `network.slint`.

Why a call of the network service failed, or a device's attempt to connect did.

```slint
import { NetworkFailureReason } from "@atria/network.slint";
```

## Values

- `failed`: It didn't work, or NetworkManager doesn't say why.
- `unavailable`: NetworkManager isn't there, or went away meanwhile.
- `not-found`: The connection, device or network the call names isn't there.
- `not-allowed`: NetworkManager's policy refused the call: the user may not.
- `timed-out`: NetworkManager or the access point didn't answer in time.
- `invalid`: NetworkManager can't use what the call asks.
- `no-secrets`: No secret to authenticate with: NetworkManager asked for the password and got none, which is also what a rejected Wi-Fi password ends in.
- `auth-failed`: The authentication or the association was refused or dropped.
- `config-failed`: The connection's settings can't be applied.
- `ip-config`: No address came: DHCP failed, link-local addressing failed, or the address is a duplicate.
- `ssid-not-found`: The network isn't in range.
- `firmware-missing`: The device needs firmware that is missing.
- `carrier`: The link went down: the cable was pulled.
