# AudioProfileCard

A struct of the `@atria` library, declared in `audioprofiles.slint`.

A sound card (a PipeWire device of media class `Audio/Device`) and its profiles.

```slint
import { AudioProfileCard } from "@atria/audioprofiles.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The device's `device.name`, such as `bluez_card.AA_BB_CC_DD_EE_FF`, which `AudioProfiles.set-profile` takes. |
| `description` | `string` | The device's `device.description`, else its name. |
| `has-bluetooth-address` | `bool` | Whether it is a Bluetooth device; `bluetooth-address` is meaningful only then. |
| `bluetooth-address` | `string` | The Bluetooth device's address, such as `AA:BB:CC:DD:EE:FF`, as `BluetoothDevice.address` writes it; meaningful while `has-bluetooth-address`. |
| `profiles` | \[[`AudioProfile`](AudioProfile.md)\] | The card's profiles in PipeWire's order. |
