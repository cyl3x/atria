# BluetoothRequestKind

An enum of the `@atria` library, declared in `bluetooth.slint`.

What pairing asks, and how to answer.

```slint
import { BluetoothRequestKind } from "@atria/bluetooth.slint";
```

## Values

- `confirm`: Whether `passkey` is the one the device shows: `accept` or `reject`.
- `authorize`: Whether the device, which can't show a code, may pair: `accept` or `reject`.
- `authorize-service`: Whether the device may use the service `uuid`: `accept` or `reject`.
- `enter-passkey`: The passkey the device shows: `enter-passkey`, or `reject`.
- `enter-pin-code`: The PIN code of an older device, often `0000`: `enter-pin-code`, or `reject`.
- `display-passkey`: Type `passkey` on the device, such as a keyboard; `entered` digits are typed so far. Needs no answer and ends with the pairing; `reject` cancels it.
- `display-pin-code`: Type `pin-code` on the device. As for `display-passkey`.
