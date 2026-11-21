//! The published state: plain data, with NetworkManager's numbers turned into enums. Reading it
//! from NetworkManager is the store's.

use std::fmt;
use std::net::IpAddr;

use atria_core::definition::{Shape, failure_reason};

/// A network interface's kernel name, such as `wlan0` or `enp3s0`, which actions address devices
/// by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InterfaceName(pub String);

impl fmt::Display for InterfaceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A connection profile's UUID, which actions address connections by: unlike its name, it's
/// unique and stays the same when the profile is renamed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionUuid(pub String);

impl fmt::Display for ConnectionUuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The network service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkState {
    /// NetworkManager's overall state.
    pub state: GlobalState,
    /// Whether the internet is reachable, as NetworkManager's connectivity check last found.
    pub connectivity: Connectivity,
    /// Whether networking is on; off is NetworkManager's airplane mode for every device.
    pub networking_enabled: bool,
    /// Whether Wi-Fi is switched on in software.
    pub wireless_enabled: bool,
    /// Whether the hardware switch lets Wi-Fi on; while it doesn't, `wireless_enabled` has no
    /// effect.
    pub wireless_hardware_enabled: bool,
    /// The connection the internet is reached through, the one to show in a bar. `None` while
    /// there's none. With a VPN up, it's the connection the VPN runs over.
    pub primary: Option<Primary>,
    /// Every network device except loopback, in NetworkManager's order, unmanaged ones included.
    pub devices: Vec<Device>,
    /// The active connections, VPNs and `WireGuard` included, loopback not.
    pub active: Vec<ActiveConnection>,
    /// The saved connection profiles except loopback, by name: what
    /// [`SetActive`](crate::SetActive) can start.
    pub connections: Vec<SavedConnection>,
    /// The Wi-Fi networks in range of every Wi-Fi device, one entry per name and device: the
    /// connected one first, then by strength. Empty unless a window reads them.
    pub access_points: Vec<AccessPoint>,
    /// The secrets NetworkManager asks this agent for, oldest first. Empty unless a window
    /// places the secret agent ([`NetworkSecretAgent`](crate::NetworkSecretAgent)). Never holds
    /// a secret.
    pub secret_requests: Vec<SecretRequest>,
}

/// How connected the computer is, over all its devices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NetworkGlobalState")]
pub enum GlobalState {
    /// NetworkManager doesn't say.
    #[default]
    Unknown,
    /// Networking is switched off.
    Asleep,
    /// No connection is up.
    Disconnected,
    /// The connections are being taken down.
    Disconnecting,
    /// A connection is being set up.
    Connecting,
    /// Connected to this computer only.
    ConnectedLocal,
    /// Connected to the local network, but not to the internet.
    ConnectedSite,
    /// Connected to the internet.
    ConnectedGlobal,
}

impl GlobalState {
    pub(crate) fn from_nm(value: u32) -> Self {
        match value {
            10 => Self::Asleep,
            20 => Self::Disconnected,
            30 => Self::Disconnecting,
            40 => Self::Connecting,
            50 => Self::ConnectedLocal,
            60 => Self::ConnectedSite,
            70 => Self::ConnectedGlobal,
            _ => Self::Unknown,
        }
    }
}

/// Whether the internet is reachable, as NetworkManager's check last found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NetworkConnectivity")]
pub enum Connectivity {
    /// Not checked: the check is off or hasn't run.
    #[default]
    Unknown,
    /// No network at all.
    None,
    /// Behind a captive portal: a login page catches the traffic.
    Portal,
    /// A network that doesn't reach the internet.
    Limited,
    /// The internet is reachable.
    Full,
}

impl Connectivity {
    pub(crate) fn from_nm(value: u32) -> Self {
        match value {
            1 => Self::None,
            2 => Self::Portal,
            3 => Self::Limited,
            4 => Self::Full,
            _ => Self::Unknown,
        }
    }
}

/// A network device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Its interface name, which actions address it by.
    pub interface: InterfaceName,
    /// What kind of device it is.
    pub kind: DeviceKind,
    /// Its state.
    pub state: DeviceState,
    /// Its IPv4 addresses, as NetworkManager sees them on the interface, its own or not.
    pub ipv4: Vec<Address>,
    /// Its IPv6 addresses, link-local ones included.
    pub ipv6: Vec<Address>,
    /// Its MAC address as text; empty where NetworkManager has none.
    pub hw_address: String,
    /// The IPv4 gateway; `None` without one.
    pub ipv4_gateway: Option<IpAddr>,
    /// The IPv6 gateway; `None` without one.
    pub ipv6_gateway: Option<IpAddr>,
    /// The DNS servers it uses: the IPv4 ones, then the IPv6 ones.
    pub dns: Vec<IpAddr>,
    /// The connection active on it, if any.
    pub connection: Option<ConnectionRef>,
    /// For a Wi-Fi device, the access point it's associated with.
    pub access_point: Option<AccessPoint>,
    /// Why the last attempt to connect failed; `Some` only while `state` is
    /// [`Failed`](DeviceState::Failed), which NetworkManager leaves again after a moment.
    pub failure: Option<NetworkFailureReason>,
    /// For a wired device, the link speed in Mb/s; `None` while NetworkManager doesn't know it,
    /// as without a cable, and for other kinds.
    pub link_speed: Option<u32>,
}

/// Why a call of the network service failed, or a device's attempt to connect did.
// NetworkManager's `NMDeviceStateReason` for the `Failed` state, grouped into what a person can
// act on, after the reasons every service shares.
#[failure_reason(
    failed = "It didn't work, or NetworkManager doesn't say why.",
    unavailable = "NetworkManager isn't there, or went away meanwhile.",
    not_found = "The connection, device or network the call names isn't there.",
    not_allowed = "NetworkManager's policy refused the call: the user may not.",
    timed_out = "NetworkManager or the access point didn't answer in time.",
    invalid = "NetworkManager can't use what the call asks."
)]
pub enum NetworkFailureReason {
    /// No secret to authenticate with: NetworkManager asked for the password and got none, which
    /// is also what a rejected Wi-Fi password ends in.
    NoSecrets,
    /// The authentication or the association was refused or dropped.
    AuthFailed,
    /// The connection's settings can't be applied.
    ConfigFailed,
    /// No address came: DHCP failed, link-local addressing failed, or the address is a duplicate.
    IpConfig,
    /// The network isn't in range.
    SsidNotFound,
    /// The device needs firmware that is missing.
    FirmwareMissing,
    /// The link went down: the cable was pulled.
    Carrier,
}

impl NetworkFailureReason {
    /// The reason of NetworkManager's `NMDeviceStateReason`.
    pub(crate) fn from_nm(value: u32) -> Self {
        match value {
            7 => Self::NoSecrets,
            8..=10 => Self::AuthFailed,
            11 => Self::TimedOut,
            4 | 65 => Self::ConfigFailed,
            5 | 6 | 15..=17 | 20..=22 | 64 => Self::IpConfig,
            53 => Self::SsidNotFound,
            35 => Self::FirmwareMissing,
            40 => Self::Carrier,
            _ => Self::Failed,
        }
    }

    /// The reason in a line of English, for a person: NetworkManager's own state reason is only
    /// grouped into the reason.
    pub(crate) const fn line(self) -> &'static str {
        match self {
            Self::Failed => "the reason isn't known",
            Self::Unavailable => "NetworkManager isn't there",
            Self::NotFound => "no such connection",
            Self::NotAllowed => "NetworkManager didn't allow it",
            Self::TimedOut => "the network didn't answer",
            Self::Invalid => "NetworkManager can't use that",
            Self::NoSecrets => "no password was given",
            Self::AuthFailed => "the authentication was refused",
            Self::ConfigFailed => "the connection's settings can't be applied",
            Self::IpConfig => "no address came",
            Self::SsidNotFound => "the network isn't in range",
            Self::FirmwareMissing => "the device's firmware is missing",
            Self::Carrier => "the link went down",
        }
    }
}

/// What kind of network device a device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "NetworkDeviceKind")]
#[expect(
    clippy::doc_markdown,
    reason = "config authors read these docs as written, without code formatting"
)]
pub enum DeviceKind {
    /// Wired Ethernet.
    Ethernet,
    /// Wi-Fi.
    Wifi,
    /// A WireGuard tunnel.
    #[shape(rename = "wireguard")]
    WireGuard,
    /// Anything else: bridges, tunnels, virtual Ethernet, modems, Bluetooth.
    Other,
}

impl DeviceKind {
    /// The kind of NetworkManager's `NMDeviceType`, or `None` for loopback, which isn't published.
    pub(crate) fn from_nm(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Ethernet),
            2 => Some(Self::Wifi),
            29 => Some(Self::WireGuard),
            32 => None,
            _ => Some(Self::Other),
        }
    }
}

/// How far a device is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "NetworkDeviceState")]
pub enum DeviceState {
    /// NetworkManager doesn't say.
    Unknown,
    /// NetworkManager leaves it alone: something else configures it, or nothing does.
    Unmanaged,
    /// It can't be used: no cable, Wi-Fi switched off, firmware missing.
    Unavailable,
    /// It could connect, but isn't connected.
    Disconnected,
    /// Connecting: preparing, configuring, getting addresses.
    Connecting,
    /// Connecting, and waiting for a secret such as a Wi-Fi password.
    NeedsAuth,
    /// Connected.
    Connected,
    /// Being disconnected.
    Disconnecting,
    /// The last attempt to connect failed.
    Failed,
}

impl DeviceState {
    pub(crate) fn from_nm(value: u32) -> Self {
        match value {
            10 => Self::Unmanaged,
            20 => Self::Unavailable,
            30 => Self::Disconnected,
            40 | 50 | 70 | 80 | 90 => Self::Connecting,
            60 => Self::NeedsAuth,
            100 => Self::Connected,
            110 => Self::Disconnecting,
            120 => Self::Failed,
            _ => Self::Unknown,
        }
    }
}

/// An IP address with its prefix length, such as `192.168.1.20/24`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address {
    /// The address.
    pub address: IpAddr,
    /// The prefix length: up to 32 for IPv4, up to 128 for IPv6.
    pub prefix: u8,
}

/// A connection, by name and UUID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionRef {
    /// Its name, such as the network's SSID or `Wired connection 1`.
    pub id: String,
    /// Its UUID.
    pub uuid: ConnectionUuid,
}

/// What kind of connection a connection is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NetworkConnectionKind")]
#[expect(
    clippy::doc_markdown,
    reason = "config authors read these docs as written, without code formatting"
)]
pub enum ConnectionKind {
    /// Wired Ethernet.
    Ethernet,
    /// Wi-Fi.
    Wifi,
    /// A VPN through one of NetworkManager's VPN plugins, such as OpenVPN.
    Vpn,
    /// WireGuard.
    #[shape(rename = "wireguard")]
    WireGuard,
    /// Anything else: bridges, tunnels, Bluetooth, mobile broadband.
    #[default]
    Other,
}

impl ConnectionKind {
    /// The kind of a `connection.type`, or `None` for loopback, which isn't published.
    pub(crate) fn from_nm(value: &str) -> Option<Self> {
        match value {
            "802-3-ethernet" => Some(Self::Ethernet),
            "802-11-wireless" => Some(Self::Wifi),
            "vpn" => Some(Self::Vpn),
            "wireguard" => Some(Self::WireGuard),
            "loopback" => None,
            _ => Some(Self::Other),
        }
    }
}

/// An active connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveConnection {
    /// Its profile's name.
    pub id: String,
    /// Its profile's UUID, which [`SetActive`](crate::SetActive) takes.
    pub uuid: ConnectionUuid,
    /// What kind of connection it is.
    pub kind: ConnectionKind,
    /// How far it's up.
    pub state: ActiveState,
    /// Whether it holds the IPv4 or IPv6 default route.
    pub default_route: bool,
    /// Whether something other than NetworkManager set it up, such as a container runtime's
    /// bridge; NetworkManager only reports it.
    pub external: bool,
    /// The devices it's active on; for a VPN, its own tunnel device once it has one.
    pub devices: Vec<InterfaceName>,
}

/// How far an active connection is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "NetworkActiveState")]
pub enum ActiveState {
    /// NetworkManager doesn't say.
    Unknown,
    /// Being set up.
    Activating,
    /// Up.
    Activated,
    /// Being taken down.
    Deactivating,
    /// Down; it leaves the list shortly.
    Deactivated,
}

impl ActiveState {
    pub(crate) fn from_nm(value: u32) -> Self {
        match value {
            1 => Self::Activating,
            2 => Self::Activated,
            3 => Self::Deactivating,
            4 => Self::Deactivated,
            _ => Self::Unknown,
        }
    }
}

/// A saved connection profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    /// Its name.
    pub id: String,
    /// Its UUID, which [`SetActive`](crate::SetActive) and [`Forget`](crate::Forget) take.
    pub uuid: ConnectionUuid,
    /// What kind of connection it is.
    pub kind: ConnectionKind,
    /// Whether NetworkManager connects it on its own when it can.
    pub autoconnect: bool,
}

/// The connection the internet is reached through, with what a bar shows of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Primary {
    /// Its profile's name.
    pub id: String,
    /// Its profile's UUID.
    pub uuid: ConnectionUuid,
    /// What kind of connection it is.
    pub kind: ConnectionKind,
    /// The device it runs on, if NetworkManager names one.
    pub interface: Option<InterfaceName>,
    /// For Wi-Fi, the access point the device is associated with.
    pub access_point: Option<AccessPoint>,
}

/// A Wi-Fi network as one device sees it: the access points that share a name, as the strongest
/// of them, or the one the device is associated with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessPoint {
    /// The Wi-Fi device that sees it.
    pub device: InterfaceName,
    /// The network's name. Bytes that aren't UTF-8 show as U+FFFD; hidden networks aren't listed.
    pub ssid: String,
    /// Signal strength in percent, from 0 to 100.
    pub strength: u8,
    /// What it takes to join.
    pub security: Security,
    /// Its frequency band.
    pub band: Band,
    /// Whether the device is associated with it.
    pub active: bool,
    /// Whether a saved connection profile exists for its name, so joining needs no password.
    pub saved: bool,
}

/// What it takes to join a Wi-Fi network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NetworkSecurity")]
pub enum Security {
    /// Nothing: an open network.
    #[default]
    Open,
    /// Nothing, but the traffic is encrypted (OWE).
    EnhancedOpen,
    /// A WEP key; the shell can't join such a network itself.
    Wep,
    /// A password: WPA, WPA2, or WPA3 personal.
    Personal,
    /// An account (802.1X); the shell can't join such a network itself.
    Enterprise,
}

/// The access point flags that say what joining takes.
const PRIVACY: u32 = 0x1;
pub(crate) const KEY_MGMT_PSK: u32 = 0x100;
const KEY_MGMT_802_1X: u32 = 0x200;
pub(crate) const KEY_MGMT_SAE: u32 = 0x400;
const KEY_MGMT_OWE: u32 = 0x800;
const KEY_MGMT_OWE_TM: u32 = 0x1000;
const KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;

impl Security {
    /// The security a saved Wi-Fi connection's `802-11-wireless-security.key-mgmt` takes; `None`,
    /// a connection without the setting, is an open network.
    pub(crate) fn from_key_management(value: Option<&str>) -> Self {
        match value {
            None => Self::Open,
            Some("owe") => Self::EnhancedOpen,
            Some("none" | "ieee8021x") => Self::Wep,
            Some("wpa-eap" | "wpa-eap-suite-b-192") => Self::Enterprise,
            // `wpa-psk` and `sae`, and the deprecated ad-hoc `wpa-none`, take a password
            Some(_) => Self::Personal,
        }
    }

    /// The security of an access point from its `Flags`, `WpaFlags`, and `RsnFlags`, ranked as
    /// nmcli ranks them: an account above a password above OWE above WEP.
    pub(crate) fn from_nm(flags: u32, wpa: u32, rsn: u32) -> Self {
        let keys = wpa | rsn;
        if keys & (KEY_MGMT_802_1X | KEY_MGMT_EAP_SUITE_B_192) != 0 {
            Self::Enterprise
        } else if keys & (KEY_MGMT_PSK | KEY_MGMT_SAE) != 0 {
            Self::Personal
        } else if keys & (KEY_MGMT_OWE | KEY_MGMT_OWE_TM) != 0 {
            Self::EnhancedOpen
        } else if flags & PRIVACY != 0 {
            Self::Wep
        } else {
            Self::Open
        }
    }
}

/// A Wi-Fi frequency band.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NetworkBand")]
pub enum Band {
    /// 2.4 GHz.
    TwoGhz,
    /// 5 GHz.
    FiveGhz,
    /// 6 GHz.
    SixGhz,
    /// Another band, such as 60 GHz, or an unknown frequency.
    #[default]
    Other,
}

impl Band {
    /// The band of a frequency in MHz.
    pub(crate) fn from_mhz(frequency: u32) -> Self {
        match frequency {
            2400..=2500 => Self::TwoGhz,
            4900..5925 => Self::FiveGhz,
            5925..=7125 => Self::SixGhz,
            _ => Self::Other,
        }
    }
}

/// The traffic through one interface, averaged over the last second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rates {
    /// The interface: the kernel's name in the counters, a device's id in what is answered.
    pub(crate) interface: InterfaceName,
    /// Bytes received per second.
    pub(crate) rx_bytes_per_second: u64,
    /// Bytes sent per second.
    pub(crate) tx_bytes_per_second: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_ranks_an_account_above_a_password_above_owe_above_wep() {
        assert_eq!(Security::from_nm(0, 0, 0), Security::Open);
        assert_eq!(Security::from_nm(PRIVACY, 0, 0), Security::Wep);
        assert_eq!(
            Security::from_nm(PRIVACY, 0, KEY_MGMT_OWE),
            Security::EnhancedOpen
        );
        assert_eq!(
            Security::from_nm(0, 0, KEY_MGMT_OWE_TM),
            Security::EnhancedOpen
        );
        assert_eq!(
            Security::from_nm(PRIVACY, KEY_MGMT_PSK, 0),
            Security::Personal
        );
        // WPA3 transition mode
        assert_eq!(
            Security::from_nm(PRIVACY, 0, KEY_MGMT_PSK | KEY_MGMT_SAE),
            Security::Personal
        );
        assert_eq!(
            Security::from_nm(PRIVACY, 0, KEY_MGMT_SAE),
            Security::Personal
        );
        assert_eq!(
            Security::from_nm(PRIVACY, KEY_MGMT_PSK, KEY_MGMT_802_1X),
            Security::Enterprise
        );
        assert_eq!(
            Security::from_nm(PRIVACY, 0, KEY_MGMT_EAP_SUITE_B_192),
            Security::Enterprise
        );
    }

    #[test]
    fn bands_follow_the_frequency() {
        assert_eq!(Band::from_mhz(2412), Band::TwoGhz);
        assert_eq!(Band::from_mhz(2484), Band::TwoGhz);
        assert_eq!(Band::from_mhz(5180), Band::FiveGhz);
        assert_eq!(Band::from_mhz(5885), Band::FiveGhz);
        assert_eq!(Band::from_mhz(5955), Band::SixGhz);
        assert_eq!(Band::from_mhz(7115), Band::SixGhz);
        assert_eq!(Band::from_mhz(60_480), Band::Other);
        assert_eq!(Band::from_mhz(0), Band::Other);
    }

    #[test]
    fn device_states_fold_the_steps_of_connecting() {
        assert_eq!(DeviceState::from_nm(10), DeviceState::Unmanaged);
        assert_eq!(DeviceState::from_nm(20), DeviceState::Unavailable);
        assert_eq!(DeviceState::from_nm(30), DeviceState::Disconnected);
        for connecting in [40, 50, 70, 80, 90] {
            assert_eq!(DeviceState::from_nm(connecting), DeviceState::Connecting);
        }
        assert_eq!(DeviceState::from_nm(60), DeviceState::NeedsAuth);
        assert_eq!(DeviceState::from_nm(100), DeviceState::Connected);
        assert_eq!(DeviceState::from_nm(110), DeviceState::Disconnecting);
        assert_eq!(DeviceState::from_nm(120), DeviceState::Failed);
        assert_eq!(DeviceState::from_nm(0), DeviceState::Unknown);
        assert_eq!(DeviceState::from_nm(130), DeviceState::Unknown);
    }

    #[test]
    fn loopback_has_no_kind_and_unknown_types_are_other() {
        assert_eq!(DeviceKind::from_nm(1), Some(DeviceKind::Ethernet));
        assert_eq!(DeviceKind::from_nm(2), Some(DeviceKind::Wifi));
        assert_eq!(DeviceKind::from_nm(29), Some(DeviceKind::WireGuard));
        assert_eq!(DeviceKind::from_nm(32), None);
        assert_eq!(DeviceKind::from_nm(13), Some(DeviceKind::Other));
        assert_eq!(ConnectionKind::from_nm("vpn"), Some(ConnectionKind::Vpn));
        assert_eq!(
            ConnectionKind::from_nm("wireguard"),
            Some(ConnectionKind::WireGuard)
        );
        assert_eq!(ConnectionKind::from_nm("loopback"), None);
        assert_eq!(
            ConnectionKind::from_nm("bridge"),
            Some(ConnectionKind::Other)
        );
    }

    #[test]
    fn global_values_outside_the_enumerations_are_unknown() {
        assert_eq!(GlobalState::from_nm(70), GlobalState::ConnectedGlobal);
        assert_eq!(GlobalState::from_nm(15), GlobalState::Unknown);
        assert_eq!(Connectivity::from_nm(2), Connectivity::Portal);
        assert_eq!(Connectivity::from_nm(9), Connectivity::Unknown);
        assert_eq!(ActiveState::from_nm(2), ActiveState::Activated);
        assert_eq!(ActiveState::from_nm(7), ActiveState::Unknown);
    }
}

/// Why NetworkManager asks for a secret.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "NetworkSecretReason")]
pub enum SecretReason {
    /// NetworkManager holds no secret for the connection: the profile leaves it to an agent, or
    /// has none yet.
    #[default]
    Missing,
    /// The last secret was refused, such as a wrong Wi-Fi password: ask again and say so.
    Rejected,
}

/// One value NetworkManager needs from the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretField {
    /// NetworkManager's name for it in the setting, such as `psk`, `wep-key0` or `password`. In a
    /// `wireguard` request: `private-key`, and `peers.<public key>.preshared-key` for a peer's
    /// pre-shared key.
    pub key: String,
    /// What to call it, in English: `Password`, `WEP key 1`, `Private key`, `Pre-shared key
    /// (aGVsbG8g…)` (a peer's, with the first 8 characters of its public key). A config that
    /// translates labels maps the `key`: a peer's by its `peers.` prefix and `.preshared-key`
    /// suffix.
    pub label: String,
    /// Whether the value is hidden as it is typed. Every field of the supported settings is.
    pub secret: bool,
}

/// A request for secrets: NetworkManager can't complete a connection without them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRequest {
    /// Counts up with every request, from 1, across restarts of the service: the actions that
    /// answer it carry it, so one typed for a request that is gone is dropped.
    pub id: u64,
    /// The connection that needs them.
    pub connection: ConnectionRef,
    /// NetworkManager's setting that holds them: `802-11-wireless-security`, `802-1x` or
    /// `wireguard`.
    pub setting: String,
    /// Why they are asked.
    pub reason: SecretReason,
    /// What to ask for, in the order to show it; never empty.
    pub fields: Vec<SecretField>,
}
