//! The network service: NetworkManager's devices, connections, and Wi-Fi networks, and traffic
//! rates per device.
//!
//! [`Network`] is an actor on atria-core's runtime and publishes one [`NetworkState`].
//! NetworkManager is read over D-Bus with zbus on the services thread through atria-dbus's
//! property mirror: the values a signal carries are applied as they come, and the state is a
//! function of the mirror, so it holds NetworkManager's own values rather than ones patched from
//! events. What costs work, the access points and their scans and the traffic counters, runs only
//! while a counting window reads `Network.access-points` or asks `Network.traffic(device-id)`.
//! Actions are absolute and go to NetworkManager, never to `nmcli`. Its backends (the system bus,
//! the counters' file) are given at construction. D-Bus types stay private: the state is plain
//! data. The crate also owns the `Network` global of the `@atria` library: [`NetworkView`] is what
//! it shows, and `ui/network.slint` is generated from it.
//!
//! # Notes
//!
//! - **NetworkManager over D-Bus** on the system bus the service is given (`Backends::system()`:
//!   `$DBUS_SYSTEM_BUS_ADDRESS` or the standard socket). No `nmcli`, no `ip monitor`, and no
//!   rtnetlink: NetworkManager's `IP4Config` and `IP6Config` objects follow the kernel's addresses,
//!   its own or not, and signal every change.
//! - **Following:** `Owners::follow` on `org.freedesktop.NetworkManager`, the service's
//!   `wait_for_backend` (`wait_any`). No owner at the start is `NotRunning`; no owner afterwards is
//!   `Left`, both `Unavailable`; another owner of the name is followed as a new one: the old one's
//!   objects are forgotten and read again.
//! - **Reading:** the state is made of objects: the manager, the saved connections' list
//!   (`ListConnections`), the devices the manager lists, a device's IP configurations, a Wi-Fi
//!   device's wireless properties and current access point, an Ethernet device's `Wired` properties
//!   (`Speed`), the active connections, and each saved connection's settings (`GetSettings`, which
//!   leaves out secrets). The mirror follows the property objects: after every change the service
//!   calls `Mirror::retain` with `Store::wanted`, so what the state refers to is tracked and what
//!   nothing refers to any more is untracked. The values a `PropertiesChanged` carries are applied
//!   as they come, a change of an access point's strength costs no `GetAll`, and a signal of an
//!   object nobody wants costs nothing. The saved connections are read with their methods,
//!   concurrently, again on `NewConnection`, `ConnectionRemoved` and `Updated`, which the mirror
//!   hands back as signals. An object whose read gets an error reply is left out until a signal
//!   names it or what refers to it again; the manager failing to read is `Unreadable` (`Retry`).
//! - **State:** NetworkManager's numbers become enums, the steps of connecting folded into one
//!   device state. Loopback is left out. `primary` is NetworkManager's `PrimaryConnection`, with
//!   its device and access point: the connection a bar shows, not the first Ethernet device; with
//!   a VPN up, it's the connection the VPN runs over. Active connections NetworkManager only
//!   reports (a container runtime's bridge) are flagged `external`. A device in the `Failed` state
//!   has the reason in the attempt of the call that started it: `set-active-attempt` fails with the
//!   second number of the device's `StateReason` (`NMDeviceStateReason`) grouped into what a person
//!   can act on (`NoSecrets`, which a rejected Wi-Fi password also ends in, `AuthFailed`,
//!   `TimedOut`, `ConfigFailed`, `IpConfig`, `SsidNotFound`, `FirmwareMissing`, `Carrier`, else
//!   `Failed`), also for a connection NetworkManager starts on its own while a window watches it.
//!   A wired device's `link_speed` is `Wired.Speed` in Mb/s,
//!   `None` at NetworkManager's 0. A device's gateways are the `Gateway` of its `IP4Config` and
//!   `IP6Config` (`None` for an empty one) and its DNS servers their `NameserverData` and
//!   `Nameservers`, IPv4 first, followed while the addresses are. `SetAutoconnect` reads the profile with `GetSettings`,
//!   does nothing when `connection.autoconnect` is as asked, and else sends the same settings with
//!   that key changed to `Update2`, flags 0: the profile stays in memory or on disk, and
//!   NetworkManager keeps the secrets the settings leave out.
//! - **Work:** while a counting window reads the access points, every Wi-Fi device's list is read
//!   and followed, one entry per name (the associated access point, else the strongest; hidden
//!   networks left out), and `RequestScan` goes out at once, every 30 s, and on `Rescan`, never
//!   within 10 s of the last request. While a binding asks for a device's traffic,
//!   `/proc/net/dev` is read at once and then at every whole second of the wall clock, one read
//!   for every device asked, and the rates are taken over the measured interval; a counter that
//!   went back counts as no traffic. A device's rates are its data interface's (`IpInterface`: a
//!   modem's `wwan0`, a phone's `bnep0`), else its own interface's. Without readers neither has a
//!   timer, and the access points other than the current ones aren't followed in the mirror.
//! - **Actions** go to NetworkManager, every call with `NO_AUTO_START`: the shell never starts a
//!   NetworkManager the user stopped. A refusal (polkit, a device that's gone) is logged and the
//!   run goes on. Joining a network activates the saved connection for its name and security if
//!   there is one; otherwise `AddAndActivateConnection2` with `persist: memory` sends the SSID
//!   and the key management of the strongest access point of that name (`wpa-psk`, `sae` for
//!   WPA3 alone, `owe`) with the password as `psk`, and NetworkManager completes the rest. WEP
//!   and enterprise networks need settings the shell doesn't make (a connection that already
//!   exists is served by the secret agent, below). The new profile lives in NetworkManager's
//!   memory until its active connection reaches `Activated`, when the service calls `Save`; one
//!   whose activation ends otherwise (`Deactivated`, or gone from the manager's list after it was
//!   read) is deleted, so a mistyped password isn't kept. Until then it doesn't count as saved:
//!   a join retried with another password makes a new profile, and the old activation's end
//!   deletes the old one. A run that restarts mid-activation forgets the pending save and the
//!   profile stays in memory. The password is a [`Secret`](atria_core::Secret), whose `Debug` is
//!   redacted; it reaches neither the state nor a log.
//! - **Secret agent:** while a `Logic` window places [`NetworkSecretAgent`], the service
//!   registers `org.freedesktop.NetworkManager.SecretAgent` with NetworkManager's `AgentManager`
//!   (`RegisterWithCapabilities`, no capabilities: VPN secrets need their plugin's dialog) and
//!   takes it back when the element goes or the run ends; without one NetworkManager has no agent
//!   and fails a connection that needs a secret it doesn't hold. A `GetSecrets` for
//!   `802-11-wireless-security` (`psk`, `wep-key0` to `wep-key3`, `leap-password`), `802-1x`
//!   (`password`, `private-key-password`) or `wireguard` (`private-key`, and
//!   `peers.<public key>.preshared-key` for each peer) becomes an entry of
//!   `NetworkState::secret_requests`, which [`AnswerSecretRequest`] and [`CancelSecretRequest`]
//!   answer; the call waits meanwhile and `CancelGetSecrets` is served. `REQUEST_NEW` (the last
//!   secret was wrong) shows as [`SecretReason::Rejected`]. Without `ALLOW_INTERACTION`, for
//!   another setting, or without an agent placed, the answer is `NoSecrets` at once; only
//!   NetworkManager's own connection may call the agent. The shell keeps no secret: `SaveSecrets`
//!   and `DeleteSecrets` succeed and store nothing, so a secret that NetworkManager leaves to an
//!   agent (`psk-flags` 1, as nm-applet and GNOME create them) is asked every time. The state
//!   never holds a secret; the values are [`Secret`](atria_core::Secret)s wiped after the answer.
//!   An identity can't be asked: an agent returns secrets only.
//! - **Recovery:** NetworkManager missing at the start, or leaving the bus, is `Unavailable`;
//!   `wait_for_backend` is `wait_any` on the name. Everything else is `Retry`.

mod agent;
mod dbus;
mod error;
mod objects;
mod scan;
mod service;
mod state;
mod store;
mod traffic;
mod view;

pub use error::Error;
pub use service::{Backends, Lane, Network, NetworkConfig};
pub use state::{
    AccessPoint, ActiveConnection, ActiveState, Address, Band, ConnectionKind, ConnectionRef,
    ConnectionUuid, Connectivity, Device, DeviceKind, DeviceState, GlobalState, InterfaceName,
    NetworkFailureReason, NetworkState, Primary, SavedConnection, SecretField, SecretReason,
    SecretRequest, Security,
};
pub use view::{
    AnswerSecretRequest, CancelSecretRequest, ConnectAccessPoint, DisconnectDevice, Forget,
    NetworkAccessPoint, NetworkActiveConnection, NetworkAddress, NetworkConnectionRef,
    NetworkDevice, NetworkPrimary, NetworkSavedConnection, NetworkSecretAgent, NetworkSecretField,
    NetworkSecretRequest, NetworkTraffic, NetworkView, Rescan, SetActive, SetAutoconnect,
    SetNetworkingEnabled, SetWirelessEnabled, Traffic,
};
