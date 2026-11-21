# NetworkSecurity

An enum of the `@atria` library, declared in `network.slint`.

What it takes to join a Wi-Fi network.

```slint
import { NetworkSecurity } from "@atria/network.slint";
```

## Values

- `open`: Nothing: an open network.
- `enhanced-open`: Nothing, but the traffic is encrypted (OWE).
- `wep`: A WEP key; the shell can't join such a network itself.
- `personal`: A password: WPA, WPA2, or WPA3 personal.
- `enterprise`: An account (802.1X); the shell can't join such a network itself.
