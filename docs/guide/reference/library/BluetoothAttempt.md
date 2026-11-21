# BluetoothAttempt

A struct of the `@atria` library, declared in `bluetooth.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { BluetoothAttempt } from "@atria/bluetooth.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`BluetoothFailure`](BluetoothFailure.md) | Why it failed, while `status` is `failed`. |
