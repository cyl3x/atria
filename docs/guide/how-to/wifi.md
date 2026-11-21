# Wi-Fi networks

Networks in range, switching Wi-Fi on and off, and joining one, with a password where needed.

```slint
import { LayerWindow, SecretField } from "@atria/lib.slint";
import { Network, NetworkAccessPoint, NetworkSecurity } from "@atria/network.slint";
import { ListView } from "std-widgets.slint";

export component WifiPanel inherits LayerWindow {
    namespace: "wifi";
    starts-hidden: true;
    escape-hides: true;
    background: #303030;
    width: 320px;
    height: 360px;

    // the network that waits for a password
    property <NetworkAccessPoint> joining;
    property <bool> has-joining;

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        Text {
            text: Network.wireless-enabled ? @tr("Wi-Fi on") : @tr("Wi-Fi off");
            color: white;
            TouchArea { clicked => { Network.set-wireless-enabled(!Network.wireless-enabled); } }
        }
        // the service scans while this list is read in a shown window, and stops when it hides
        ListView {
            for ap in Network.access-points: Rectangle {
                height: 28px;
                HorizontalLayout {
                    spacing: 6px;
                    Text { text: ap.ssid; color: ap.active ? yellow : white; horizontal-stretch: 1; }
                    Text { text: Math.round(ap.strength * 100) + " %"; color: #bbbbbb; }
                }
                TouchArea {
                    clicked => {
                        if ap.saved || ap.security == NetworkSecurity.open {
                            Network.connect-access-point(ap.device-id, ap.ssid, ap.security, "");
                        } else {
                            root.joining = ap;
                            root.has-joining = true;
                        }
                    }
                }
            }
        }
        if root.has-joining: SecretField {
            color: white;
            autofocus: true;
            key: root.joining.id;
            submitted(secret) => {
                Network.connect-access-point(root.joining.device-id, root.joining.ssid, root.joining.security, secret);
                root.has-joining = false;
            }
        }
    }
}
```

- **Scanning follows the reader.** The service follows and scans for networks only while a shown window reads `Network.access-points`; the scan repeats every 30 s while it does and stops when the window hides. `Network.rescan()` asks every Wi-Fi device to scan now, at most once every 10 s.
- **An access point** has an `ssid`, `strength` (0 to 1), `security` (`open`, `enhanced-open`, `wep`, `personal`, `enterprise`), `band`, whether it is `active` and whether a connection is `saved` for it.
- **`Network.connect-access-point(device-id, ssid, security, password)`** joins with the saved connection of that security if there is one, else makes a new one with the password (empty for an open network, or to have NetworkManager ask for it).
- **A password NetworkManager asks for** (a wrong one, a profile that leaves it to an agent, 802.1X) arrives as a request: [a password dialog for NetworkManager](wifi-password.md).
- **Saved networks:** `Network.saved-connections` lists them; `set-active(saved-connection-id, active)` brings one up or takes it down (see [its attempt](attempts.md)), `disconnect-device(device-id)` leaves, `forget(saved-connection-id)` removes it.
- **The state** of a device is `NetworkDevice.state` (`connecting`, `needs-auth`, `connected`, `failed`, …); why a connection failed is in the [attempt](attempts.md) of the call that started it (`Network.set-active-attempt(id)`, `Network.connect-access-point-attempt(device-id, ssid)`), with a `NetworkFailureReason`. `Network.state`, `connectivity` and `primary` summarise. A radio that is hard-blocked has `wireless-hardware-enabled` false.
- **Rates.** `Network.traffic(device-id)` is a query for the device's rates, answered while a window queries it; its `known` is false until the second sample.

Reference: [`Network`](../reference/library/Network.md).
