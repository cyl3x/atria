# Bluetooth

A global of the `@atria` library, declared in `bluetooth.slint`.

Bluetooth, from the bluetooth service on BlueZ: adapters, devices, pairing, and whether the
radio is blocked.

Discovery, finding devices to pair, takes airtime from Bluetooth audio: it runs on every adapter
that's on while a counting window places `BluetoothDiscovery {}`, such as a panel that lists the
devices: placed in the panel, it runs while the panel is shown. Without one, the adapters,
devices and radio blocks are followed only while a counting window reads them, and nothing
discovers.

Pairing may ask the user something, which the shell can answer only while a `Logic` window
places `BluetoothPairingAgent {}`: `Bluetooth.request` while `has-request`, answered with
`accept`, `reject`, `enter-passkey`, or `enter-pin-code`, as its kind says. Without one BlueZ
has no agent from this shell, and a pairing that needs a question fails.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches BlueZ with an adapter; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `adapters` | `in` | \[[`BluetoothAdapter`](BluetoothAdapter.md)\] | Every adapter, keyed by `id`, the default one first.<br><br>Kept current only while a counting window reads it. |
| `has-adapter` | `in` | `bool` | Whether `adapter` is known: it is meaningful only while this is true. |
| `adapter` | `in` | [`BluetoothAdapter`](BluetoothAdapter.md) | The first of `adapters`, powered or not: the one to show; meaningful while `has-adapter`.<br><br>Kept current only while a counting window reads it. |
| `devices` | `in` | \[[`BluetoothDevice`](BluetoothDevice.md)\] | Every adapter's devices, keyed by `id`: connected first, then paired, then those with a name. Of the devices seen while discovering and not paired, the 128 strongest show.<br><br>Kept current only while a counting window reads it. |
| `discovering` | `in` | `bool` | Whether an adapter is discovering, for the shell or another program.<br><br>Kept current only while a counting window reads it. |
| `has-rfkill` | `in` | `bool` | Whether `rfkill` is known: it is meaningful only while this is true. |
| `rfkill` | `in` | [`BluetoothRfkill`](BluetoothRfkill.md) | Whether the radios are blocked; meaningful while `has-rfkill`.<br><br>Kept current only while a counting window reads it. |
| `has-request` | `in` | `bool` | Whether `request` is known: it is meaningful only while this is true. |
| `request` | `in` | [`BluetoothRequest`](BluetoothRequest.md) | Pairing's question waiting for an answer; meaningful while `has-request`. Empty unless a `Logic` window places `BluetoothPairingAgent`. |

## Queries

| Signature | Description |
|---|---|
| `pure callback pair-attempt(device-id: string) -> BluetoothAttempt` | How the latest `pair` call on this device-id went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |
| `pure callback set-connected-attempt(device-id: string) -> BluetoothAttempt` | How the latest `set-connected` call on this device-id went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-powered(adapter-id: string, powered: bool)` | setter on `adapter-id` | Turns an adapter on or off; on lifts a soft rfkill block first, where it may. It does nothing when the adapter is as asked, and a refusal (a radio that is blocked and can't be lifted included, which `Bluetooth.rfkill` shows) is logged at `warn` with BlueZ's text; the adapter's `powered` shows the state. |
| `callback set-discoverable(adapter-id: string, discoverable: bool)` | setter on `adapter-id` | Makes an adapter visible to other devices, or hides it. The adapter must be on: BlueZ refuses otherwise, which is logged at `warn` with BlueZ's text. It does nothing when the adapter is as asked. Visibility ends by itself after BlueZ's `DiscoverableTimeout` (180 seconds unless the system says otherwise); the adapter's `discoverable` shows what BlueZ reports. |
| `callback pair(device-id: string)` | command | Pairs with a device, then trusts and connects it. Its attempt (`pair-attempt`) is `busy` through the whole pairing, the questions of `Bluetooth.request` included, then `done`, or `failed` with `authentication-failed` (the codes didn't match), `rejected` (the user or the device refused), `unreachable` (the device didn't answer) or another reason. A pairing the person cancelled ends `failed` as `cancelled`, which is not an error to show. |
| `callback set-trusted(device-id: string, trusted: bool)` | setter on `device-id` | Trusts a device, so it may connect without asking, or distrusts it. |
| `callback set-alias(adapter-id: string, alias: string)` | setter on `adapter-id` | Renames an adapter, which BlueZ keeps across restarts. An empty alias restores the system's name. BlueZ cuts a longer one to 247 bytes and refuses it only when the cut splits a character, which the log shows. |
| `callback set-blocked(device-id: string, blocked: bool)` | setter on `device-id` | Refuses a device's connections, or accepts them again. Blocking a connected device disconnects it. |
| `callback set-connected(device-id: string, connected: bool)` | setter on `device-id` | Connects a paired device, or disconnects a device. A device that is as asked already is done at once. Its attempt (`set-connected-attempt`) is `busy` while BlueZ connects or disconnects, then `done`, or `failed` with `unreachable` (the device didn't answer) or another reason. |
| `callback forget(device-id: string)` | command | Removes a device and its pairing. |
| `callback accept(request-id: string)` | command | Answers yes to pairing's question, or closes a code shown. |
| `callback reject(request-id: string)` | command | Answers no to pairing's question, or cancels the pairing of a code shown. |
| `callback enter-passkey(request-id: string, passkey: string)` | command | Answers with the passkey the device shows, up to six digits. Anything else is ignored and the question stays open. |
| `callback enter-pin-code(request-id: string, pin-code: string)` | command | Answers with a PIN code of 1 to 16 ASCII characters. Anything else is ignored and the question stays open. |

## Use

```slint
import { Bluetooth } from "@atria/bluetooth.slint";
```

Shown in `examples/features/bluetooth`, `examples/cytria`, `examples/gnotria`, `examples/noctria`.

How-to: [Bluetooth devices and pairing requests](../../how-to/bluetooth.md), [A list from a service](../../how-to/service-list.md), [A switch bound to a service](../../how-to/toggle.md).
