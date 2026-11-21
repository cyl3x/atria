# A switch bound to a service

A switch that shows what the system says and writes an absolute value.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Network } from "@atria/network.slint";

export component Switches inherits LayerWindow {
    namespace: "switches";
    background: #303030;

    VerticalLayout {
        padding: 6pt;
        // the switch shows what the service says and writes an absolute value
        Rectangle {
            height: 24px;
            Text {
                text: Network.wireless-enabled ? @tr("Wi-Fi: on") : @tr("Wi-Fi: off");
                color: Network.wireless-hardware-enabled ? white : gray;
            }
            TouchArea {
                // a radio that a hardware switch blocks cannot be turned on
                enabled: Network.wireless-hardware-enabled;
                clicked => { Network.set-wireless-enabled(!Network.wireless-enabled); }
            }
        }
    }
}
```

- **Read the service, write absolutely.** The switch's state is the service's property (`Network.wireless-enabled`), never a flag of the config's that could disagree. A click calls the setter with the opposite value (`set-wireless-enabled(enabled)`). When the service answers, the property changes and the switch follows.
- **No optimistic state.** A control that flips its own copy and then waits shows a lie when the service refuses.
- **Availability.** A switch for a backend that can be absent binds `enabled` to `available` (`Bluetooth.available`) or to a hardware flag, and shows `availability` where it helps.
- **A temporary state** (do-not-disturb for an hour, a power profile until the game ends) is a [lease](leases.md).

Reference: [`Network`](../reference/library/Network.md), [`Bluetooth`](../reference/library/Bluetooth.md).
