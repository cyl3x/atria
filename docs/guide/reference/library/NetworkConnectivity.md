# NetworkConnectivity

An enum of the `@atria` library, declared in `network.slint`.

Whether the internet is reachable, as NetworkManager's check last found.

```slint
import { NetworkConnectivity } from "@atria/network.slint";
```

## Values

- `unknown`: Not checked: the check is off or hasn't run.
- `none`: No network at all.
- `portal`: Behind a captive portal: a login page catches the traffic.
- `limited`: A network that doesn't reach the internet.
- `full`: The internet is reachable.
