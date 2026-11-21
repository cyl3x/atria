# BluetoothAdapter

A struct of the `@atria` library, declared in `bluetooth.slint`.

A Bluetooth adapter: the computer's own radio.

```slint
import { BluetoothAdapter } from "@atria/bluetooth.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its address, such as `AA:BB:CC:DD:EE:FF`, which `Bluetooth.set-powered` takes and `BluetoothDevice.adapter-id` names. |
| `name` | `string` | The system's name for it. |
| `alias` | `string` | What to show: the user's name for it, or the system's. |
| `powered` | `bool` | Whether it's on. |
| `discovering` | `bool` | Whether it's discovering, for the shell or another program. |
| `discoverable` | `bool` | Whether other devices can find it. |
