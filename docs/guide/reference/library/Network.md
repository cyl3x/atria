# Network

A global of the `@atria` library, declared in `network.slint`.

The network, from the network service on NetworkManager: devices, connections, Wi-Fi networks,
and traffic rates (`traffic(device-id)`).

Wi-Fi networks and traffic rates cost work: the service follows and scans for networks while a
counting window reads `access-points`, and samples the counters while a binding asks
`traffic(device-id)`.

A connection NetworkManager can't complete on its own (a saved Wi-Fi network whose password it
doesn't hold, a wrong password, an 802.1X connection) asks the shell for its secrets: one entry
in `secret-requests`, which `answer-secret-request` answers with a value per field and
`cancel-secret-request` cancels. The shell is NetworkManager's secret agent only while a `Logic`
window places `NetworkSecretAgent {}`; without one NetworkManager fails such a connection at
once, as it does without an agent. Secrets are asked every time: the shell keeps none. VPN
secrets aren't asked.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches NetworkManager; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `state` | `in` | [`NetworkGlobalState`](NetworkGlobalState.md) | How connected the computer is, as NetworkManager sees it. |
| `connectivity` | `in` | [`NetworkConnectivity`](NetworkConnectivity.md) | Whether the internet can be reached, as NetworkManager checked. |
| `networking-enabled` | `in` | `bool` | Whether networking is on; off is airplane mode for every device, as `set-networking-enabled` sets it. |
| `wireless-enabled` | `in` | `bool` | Whether Wi-Fi is switched on. |
| `wireless-hardware-enabled` | `in` | `bool` | Whether the hardware switch lets Wi-Fi on; while it doesn't, Wi-Fi stays off. |
| `has-primary` | `in` | `bool` | Whether `primary` is known: it is meaningful only while this is true. |
| `primary` | `in` | [`NetworkPrimary`](NetworkPrimary.md) | The connection the internet is reached through; meaningful while `has-primary`. |
| `devices` | `in` | \[[`NetworkDevice`](NetworkDevice.md)\] | Every network device but loopback, in NetworkManager's order, unmanaged ones included. The `id`s stay while the device exists. |
| `active-connections` | `in` | \[[`NetworkActiveConnection`](NetworkActiveConnection.md)\] | The connections that are up, VPNs included, in NetworkManager's order. The `id`s stay while the connection is up. |
| `saved-connections` | `in` | \[[`NetworkSavedConnection`](NetworkSavedConnection.md)\] | The saved connections, by name. The `id`s stay while the profile exists. |
| `access-points` | `in` | \[[`NetworkAccessPoint`](NetworkAccessPoint.md)\] | The Wi-Fi networks in range, one per name and device: the connected one first, then by strength. The `id` stays while the device sees the network. While they are read, the service asks for a scan every 30 s.<br><br>Kept current only while a counting window reads it. |
| `secret-requests` | `in` | \[[`NetworkSecretRequest`](NetworkSecretRequest.md)\] | The requests for secrets that wait for the user, oldest first; empty unless a `Logic` window places `NetworkSecretAgent`. The `id`s stay while the request waits. Show the first (or each) and answer it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback traffic(device-id: string) -> NetworkTraffic` | The traffic through the device `device-id` names, the `id` of a `Network.devices` row (its interface name, such as `wlan0`): `known` is false until the second sample. The service samples the counters once a second, at every whole second of the wall clock, while a binding asks, and not at all otherwise. One read of the kernel's counters serves every device. A device the service doesn't know stays unknown, and the log says so.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback connect-access-point-attempt(device-id: string, ssid: string) -> NetworkAttempt` | How the latest `connect-access-point` call on this device-id and ssid went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |
| `pure callback set-active-attempt(saved-connection-id: string) -> NetworkAttempt` | How the latest `set-active` call on this saved-connection-id went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-networking-enabled(enabled: bool)` | setter | Switches networking on or off: off, NetworkManager disconnects everything and leaves every device unmanaged, which is airplane mode for the whole computer; `networking-enabled` follows. |
| `callback set-wireless-enabled(enabled: bool)` | setter | Switches Wi-Fi on or off. |
| `callback connect-access-point(device-id: string, ssid: string, security: NetworkSecurity, password: string)` | command | Joins a Wi-Fi network with a device: its saved connection of that security if there is one, else a new one with the password (empty for an open network, or to have NetworkManager ask for it). |
| `callback set-active(saved-connection-id: string, active: bool)` | setter on `saved-connection-id` | Starts or takes down a saved connection, such as a VPN: `active` is whether it should be up. A connection that is as asked already is done at once. Its attempt (`set-active-attempt`) follows the connection until it is up or down, also when NetworkManager starts it on its own while a window watches. |
| `callback set-autoconnect(saved-connection-id: string, autoconnect: bool)` | setter on `saved-connection-id` | Switches whether NetworkManager starts a saved connection by itself when it can, as `NetworkSavedConnection.autoconnect` shows. Does nothing when the connection is as asked, or isn't known. Only that setting changes, and the saved secrets, a Wi-Fi password among them, stay. NetworkManager's refusal is logged at `warn`. |
| `callback disconnect-device(device-id: string)` | command | Disconnects a device; it stays disconnected until a connection is started on it. |
| `callback forget(saved-connection-id: string)` | command | Deletes a saved connection. |
| `callback rescan()` | command | Asks every Wi-Fi device to scan now, at most once every 10 s. |
| `callback answer-secret-request(secret-request-id: string, values: [string])` | command | Answers the request `secret-request-id` names with a value for each of its `fields`, in their order; the connection continues. Does nothing unless that request waits, the number of values is the number of fields and none is empty. The values aren't kept, logged, or put in any state: clear the fields that held them. |
| `callback cancel-secret-request(secret-request-id: string)` | command | Cancels the request `secret-request-id` names: NetworkManager learns that the user refused and fails the connection. |

## Use

```slint
import { Network } from "@atria/network.slint";
```

Shown in `examples/features/network`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 1 more.

How-to: [Show a call's progress and failure](../../how-to/attempts.md), [Reserving space for data that arrives late](../../how-to/reserve-space.md), [A switch bound to a service](../../how-to/toggle.md), [A password dialog for NetworkManager](../../how-to/wifi-password.md), [Wi-Fi networks](../../how-to/wifi.md).
