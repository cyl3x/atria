# BluetoothFailure

A struct of the `@atria` library, declared in `bluetooth.slint`.

Why a call failed: the reason to decide on, and a line for a person.

```slint
import { BluetoothFailure } from "@atria/bluetooth.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `reason` | [`BluetoothFailureReason`](BluetoothFailureReason.md) | The reason, to decide on. |
| `detail` | `string` | A line for a person: why it failed. Never parsed. |
