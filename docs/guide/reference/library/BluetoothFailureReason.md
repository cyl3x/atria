# BluetoothFailureReason

An enum of the `@atria` library, declared in `bluetooth.slint`.

Why a call of the bluetooth service failed: BlueZ's error names grouped into what a person can
act on, after the reasons every service shares. `detail` is BlueZ's own text.

```slint
import { BluetoothFailureReason } from "@atria/bluetooth.slint";
```

## Values

- `failed`: It didn't work, or BlueZ doesn't say why.
- `unavailable`: BlueZ isn't there, or went away meanwhile.
- `not-found`: The adapter or device the call names isn't there.
- `not-allowed`: BlueZ can't do it now: the adapter is off, the radio is blocked, or the policy refuses.
- `timed-out`: BlueZ or the device didn't answer in time.
- `invalid`: BlueZ can't use what the call asks.
- `authentication-failed`: The codes didn't match, or the device's keys changed.
- `rejected`: The user or the device refused the pairing.
- `cancelled`: The pairing was cancelled, or its question went unanswered. It is not a failure to show.
- `unreachable`: The device didn't answer: it's off, out of range, or not accepting connections.
