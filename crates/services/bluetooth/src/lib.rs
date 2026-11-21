//! The bluetooth service: BlueZ's adapters and devices, pairing, and whether the radio is blocked.
//!
//! [`Bluetooth`] is an actor on atria-core's runtime and publishes one [`BluetoothState`]. BlueZ
//! is reached on the system bus with zbus on the services thread through atria-dbus's property
//! mirror: its objects come through its object manager, the values a signal carries are applied
//! as they come, and the properties the state doesn't show (a device's advertisement data while
//! discovering) are dropped before they wake anybody. The state is a function of the mirror. What
//! costs work runs only while the windows need it: the objects are followed while a counting
//! window reads `Bluetooth.adapters`, `adapter`, `devices` or `discovering` or places
//! [`BluetoothDiscovery`] or [`BluetoothPairingAgent`], rfkill while one reads `rfkill`, discovery
//! while one places `BluetoothDiscovery`, and the pairing agent while one places
//! `BluetoothPairingAgent`. Its backends are given at construction, and D-Bus types stay private:
//! the state is plain data. The crate also owns the `Bluetooth` global of the `@atria` library:
//! [`BluetoothView`] is what it shows, and `ui/bluetooth.slint` is generated from it.
//!
//! # Notes
//!
//! - **zbus, not bluer:** bluer's D-Bus side is dbus-rs on the C libdbus, with dbus-tokio and
//!   dbus-crossroads: a second D-Bus stack beside zbus, and no extra threads wanted. Its adapter
//!   event stream also misses events. The crate talks to BlueZ on the
//!   system bus it's given (`Backends::system()`).
//! - **Names:** `Owners::follow` on `org.bluez` before the mirror subscribes, and a run ends with
//!   `BluezGone` when the owner is no longer the one it started with: the pairing agent is
//!   registered with a particular BlueZ, so a restarted BlueZ is a new run, which waits as
//!   `Unavailable` until `wait_for_backend` finds an adapter. No BlueZ at the start is `NoBluez`.
//! - **Reading:** the mirror follows BlueZ's object manager at `/` (`manage`) for `Adapter1`,
//!   `Device1` and `Battery1`: `GetManagedObjects` once, then `InterfacesAdded` (which carries the
//!   properties, the object's first read) and `InterfacesRemoved`, both consumed by the mirror,
//!   and `PropertiesChanged` applied by the values it carries. A shown device's change costs no
//!   `GetAll`; only a property a signal invalidates (BlueZ invalidates `RSSI` when discovery
//!   ends) is read again. The state is a pure function of the mirror, rfkill and the agent's
//!   question (`objects.rs`). An object enters the state
//!   only with its address (and a device's adapter). Without readers the mirror follows nothing:
//!   the start reads the objects once for the first state, and the state is published again only
//!   while they are followed. An action that names an object while they aren't reads them once.
//! - **Quiet streams:** the owner is subscribed to by interface (the object manager's signals, then
//!   `PropertiesChanged` per kept interface by `arg0`), so media players reporting their position
//!   and GATT notifications wake nobody. `Mirror::filter` keeps only the properties the state shows
//!   (`Interface::shown`): `ManufacturerData` and `ServiceData`, which change with advertisements
//!   while discovering, are dropped before they are stored, cost no read and wake nobody; discovery
//!   sets `DuplicateData: false` so BlueZ doesn't signal every repeated advertisement.
//! - **Backpressure:** zbus doesn't drop signals: a stream whose queue fills stops the connection's
//!   reader, replies included. The mirror's queues are 512 each, and the operations run on calls of
//!   their own, so pairing never blocks the agent's question it waits for.
//! - **State:** adapters, the default first (lowest `hciN`); devices of every adapter, keyed by
//!   adapter and device address, connected first, then paired or bonded, then those with a `Name`,
//!   then by alias and address; `RSSI` while discovering; the battery from `Battery1`; the icon
//!   name as a kind. rfkill's block, and the agent's question.
//! - **Actions** are absolute and keyed by address. Each operation runs on a call of its own,
//!   ordered per object and operation. An action repeating the operation running on the same
//!   object is dropped, and a setter does nothing when the property is as asked.
//! - **Attempts:** `SetConnected` and `Pair` have one that ends with BlueZ's answer (a pairing's
//!   with the whole pairing, the agent's questions included), failed with a reason BlueZ's error
//!   names map to and its text as the detail. `SetPowered`, `SetDiscoverable`, `SetTrusted`,
//!   `SetAlias`, `SetBlocked` and `Forget` are best effort: a failure is logged at
//!   `warn`. `Pair` pairs, then trusts and connects,
//!   trusting after pairing keeps no device that failed to pair. `Pair` and a connect are tried
//!   once more after 1 s when the device didn't answer (page timeout, a connection aborted
//!   locally); `AlreadyExists` and `AlreadyConnected` count as done. An action that names no
//!   adapter or device the service knows fails `not-found` where it has an attempt, and is
//!   dropped otherwise.
//! - **Visibility:** `SetDiscoverable` writes `Adapter1.Discoverable`; `DiscoverableTimeout` is
//!   left as the system has it, so BlueZ ends the visibility by itself (180 s by default), and
//!   the adapter's `discoverable` follows BlueZ's property. An adapter that's off is refused
//!   (`NotReady`, logged at `warn`).
//! - **Discovery** while a counting window places [`BluetoothDiscovery`]: the service starts and
//!   stops the sessions, so an adapter that appears or is turned on while it's wanted discovers
//!   too. A session runs while it's wanted and the adapter is on; its start and stop calls never
//!   overlap (BlueZ answers a stop during an unconfirmed start with `InProgress`). A failed start
//!   is tried again once it's wanted anew or the adapter was off, and its failure is logged. BlueZ
//!   ends the sessions of an adapter turned off. Ending discovery calls `StopDiscovery` and waits
//!   for it, and BlueZ ends the discovery of a connection that closes anyway: discovery takes
//!   airtime from Bluetooth audio, so it must really stop.
//! - **Agent:** while a `Logic` window places [`BluetoothPairingAgent`], `org.bluez.Agent1` at
//!   `/org/atria/bluetooth/agent` is registered as `KeyboardDisplay`, BlueZ's default agent, so it
//!   also answers pairings that devices start. That capability gives every pairing method:
//!   comparing a passkey (MITM-protected) where both sides have a display, typing a passkey on
//!   whichever side has the keyboard, a PIN for devices before Bluetooth 2.1, and Just Works only
//!   with devices that can neither show nor take a code. `NoInputNoOutput` would need no UI but
//!   make every pairing Just Works, unauthenticated, keyboards included. Each question appears as
//!   `request` with an id and is answered with `Accept`, `Reject`, `EnterPasskey` or
//!   `EnterPinCode`; one shown to the user (`DisplayPasskey`, `DisplayPinCode`) ends with its
//!   pairing, and rejecting it cancels the pairing. A PIN code or passkey BlueZ would refuse sends
//!   nothing, and the question stays open. A question BlueZ cancels, or one replaced, ends as
//!   cancelled; an unanswered one times out in BlueZ. Taking the agent back ends a waiting
//!   question as cancelled.
//! - **rfkill:** `/dev/rfkill` through `AsyncFd`: an event per radio right after it's opened (read
//!   during the open, so the first state has them), then one per change, 8 bytes each; no polling.
//!   Bluetooth radios count together, the adapters' own and platform switches. udev makes it mode
//!   0664 and systemd's `uaccess` tag gives the seat's active user a write ACL (checked on NixOS:
//!   `user:<name>:rw-`); the service opens it for writing and falls back to reading only
//!   (`can_unblock: false`). The device is read only while a window reads `rfkill`, and brought up
//!   to date before an action turns an adapter on. Turning an adapter on while soft-blocked first
//!   writes `CHANGE_ALL` for the Bluetooth type, what `rfkill unblock bluetooth` does, on a
//!   blocking thread; the kernel lifts the block within the write, so `Powered` is set right
//!   after. BlueZ answers `org.bluez.Error.Blocked` while a block stays, which fails the
//!   attempt `not-allowed`. A platform switch that removes the adapter from the bus while it
//!   blocks it leaves the service unavailable, with nothing to turn on.
//! - **Recovery:** BlueZ not running, leaving the bus, or running without an adapter is
//!   `Unavailable`; `wait_for_backend` follows the owner and manages BlueZ's objects in a mirror,
//!   then resolves once it has an adapter. BlueZ isn't started through D-Bus activation: systemd
//!   starts it when an adapter appears. Everything else is `Retry`.

mod agent;
mod bluez;
mod error;
mod objects;
mod rfkill;
mod service;
mod state;
mod view;

pub use error::Error;
pub use rfkill::RfkillSource;
pub use service::{Backends, Bluetooth, BluetoothConfig, Lane};
pub use state::{
    Adapter, Address, AgentRequest, BluetoothFailureReason, BluetoothState, Device, DeviceId,
    DeviceKind, Operation, RequestId, RequestKind, Rfkill,
};
pub use view::{
    Accept, BluetoothAdapter, BluetoothDevice, BluetoothDiscovery, BluetoothPairingAgent,
    BluetoothRequest, BluetoothRequestKind, BluetoothView, EnterPasskey, EnterPinCode, Forget,
    Pair, Reject, SetAlias, SetBlocked, SetConnected, SetDiscoverable, SetPowered, SetTrusted,
};
