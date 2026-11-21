# BluetoothRequest

A struct of the `@atria` library, declared in `bluetooth.slint`.

A question pairing asks the user.

```slint
import { BluetoothRequest } from "@atria/bluetooth.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | What the answer names it by. |
| `device-id` | `string` | The id of the device being paired, as in `BluetoothDevice.id`. |
| `alias` | `string` | What to show for the device. |
| `kind` | [`BluetoothRequestKind`](BluetoothRequestKind.md) | What the request asks for. |
| `passkey` | `string` | For `confirm` and `display-passkey`: six digits, with leading zeros. |
| `entered` | `int` | For `display-passkey`: how many digits are typed on the device so far. |
| `pin-code` | `string` | For `display-pin-code`: the code to type. |
| `uuid` | `string` | For `authorize-service`: the service's UUID. |
