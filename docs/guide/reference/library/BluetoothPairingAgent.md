# BluetoothPairingAgent

A component of the `@atria` library, declared in `bluetooth.slint`.

Makes the shell BlueZ's pairing agent while it exists: pairing's questions, from this shell or
from a device that starts a pairing, show in `Bluetooth.request`. Place it with the dialog that
shows them.

It acts while it exists in a counting window.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { BluetoothPairingAgent } from "@atria/bluetooth.slint";
```
