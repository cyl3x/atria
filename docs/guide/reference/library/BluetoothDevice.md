# BluetoothDevice

A struct of the `@atria` library, declared in `bluetooth.slint`.

A device an adapter knows: paired with it, or found while discovering.

```slint
import { BluetoothDevice } from "@atria/bluetooth.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Which device this is, with which adapter: `ADAPTER/DEVICE` addresses. The device actions take it. |
| `adapter-id` | `string` | Its adapter's `id`. |
| `address` | `string` | Its own address. |
| `alias` | `string` | What to show: the user's name for it, its own name, or its address. |
| `has-name` | `bool` | Whether the device gave itself a name; `name` is meaningful only then. |
| `name` | `string` | The name it gives itself; meaningful while `has-name`, else its alias is only its address. |
| `kind` | [`BluetoothDeviceKind`](BluetoothDeviceKind.md) | What kind of device it is, for its icon. |
| `paired` | `bool` | Whether it is paired. |
| `bonded` | `bool` | Whether its pairing keys are stored, so it pairs again without asking. |
| `trusted` | `bool` | Whether it may connect without asking. |
| `connected` | `bool` | Whether it is connected. |
| `blocked` | `bool` | Whether its connections are refused. |
| `has-battery` | `bool` | Whether the device reports a charge; `battery` is meaningful only then. |
| `battery` | `float` | Its battery's charge, 0 to 1, while it's connected and reports one; meaningful while `has-battery`. |
| `has-rssi` | `bool` | Whether an adapter has heard the device; `rssi` is meaningful only then. |
| `rssi` | `int` | Its signal strength in dBm, such as -60, while discovering; meaningful while `has-rssi`. |
