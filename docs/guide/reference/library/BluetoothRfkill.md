# BluetoothRfkill

A struct of the `@atria` library, declared in `bluetooth.slint`.

Whether the Bluetooth radios are blocked, over all of them.

```slint
import { BluetoothRfkill } from "@atria/bluetooth.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `soft-blocked` | `bool` | Blocked by software, such as airplane mode; turning an adapter on lifts it when `can-unblock`. |
| `hard-blocked` | `bool` | Blocked by a switch or the firmware; no software can lift it. |
| `can-unblock` | `bool` | Whether the shell may lift a soft block. |
