# BluetoothDiscovery

A component of the `@atria` library, declared in `bluetooth.slint`.

Discovers devices while it exists: every adapter that's on looks for devices to pair, one that
comes or is turned on meanwhile too. Place it where the device list is, so that discovery ends
with it.

It acts while it exists in a counting window.

```slint
import { BluetoothDiscovery } from "@atria/bluetooth.slint";
```
