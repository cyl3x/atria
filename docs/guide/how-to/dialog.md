# A window that shows itself

A window that is shown while a condition holds, and hidden when it stops.

```slint
import { Layer, LayerWindow } from "@atria/lib.slint";
import { Power } from "@atria/power.slint";

// shown while the battery is low, with nothing to show or hide it
export component LowBattery inherits LayerWindow {
    namespace: "low-battery";
    layer: Layer.overlay;
    starts-hidden: true;
    shown-while: Power.on-battery && Power.has-summary && Power.summary.level < 0.2;
    linger: 200ms;
    width: 260px;
    height: 80px;
    background: #603030;

    Text { text: @tr("battery at {} %", round(Power.summary.level * 100)); color: white; }
}
```

- **The rules** (`starts-hidden` is required, only the changes count, the last request wins, a per-output window follows its own condition) are in [showing a window while something holds](../window-behaviour.md#showing-a-window-while-something-holds).
- **A request from a service** is the usual condition: `Polkit.has-request` ([an authentication dialog](polkit.md)), `Pinentry.has-request` ([a passphrase dialog](pinentry.md)), `Bluetooth.has-request` ([Bluetooth](bluetooth.md)), `Network.secret-requests.length > 0` ([a password dialog](wifi-password.md)). A dialog that asks for approval must not act on a stray key: [consent](consent.md).

Reference: [`LayerWindow`](../reference/library/LayerWindow.md).
