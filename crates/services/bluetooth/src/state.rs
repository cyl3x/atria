//! The published state: plain data, and the order its lists are in.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use atria_core::definition::{Shape, failure_reason};

use crate::Error;

/// A Bluetooth device address, written `AA:BB:CC:DD:EE:FF`. It identifies an adapter, and together
/// with its adapter's, a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address(pub [u8; 6]);

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(":")?;
            }
            write!(f, "{byte:02X}")?;
        }
        Ok(())
    }
}

impl FromStr for Address {
    type Err = Error;

    /// Parses six two-digit hexadecimal bytes separated by colons, in either case.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidAddress`] for any other text.
    fn from_str(text: &str) -> Result<Self, Error> {
        let invalid = || Error::InvalidAddress(text.to_owned());
        let mut bytes = [0; 6];
        let mut parts = text.split(':');
        for byte in &mut bytes {
            let part = parts.next().ok_or_else(invalid)?;
            // from_str_radix alone would take a sign
            if part.len() != 2 || !part.bytes().all(|digit| digit.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            *byte = u8::from_str_radix(part, 16).map_err(|_not_hex| invalid())?;
        }
        if parts.next().is_some() {
            return Err(invalid());
        }
        Ok(Self(bytes))
    }
}

/// A device as one adapter knows it: a device paired with two adapters is two devices. Stable
/// across restarts of the service and of BlueZ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId {
    /// The adapter's address.
    pub adapter: Address,
    /// The device's address.
    pub device: Address,
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.adapter, self.device)
    }
}

/// Which agent request an answer is for. Unique within a service's lifetime, across its restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(pub u64);

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The bluetooth service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BluetoothState {
    /// Every adapter, the default one first: the one with the lowest index, `hci0` on most
    /// machines. While the service is available, there's at least one.
    pub adapters: Vec<Adapter>,
    /// Every adapter's devices, paired ones and the 128 strongest of those seen while discovering.
    /// Connected ones come first, then paired ones, then those with a name; within each, by alias
    /// and address.
    pub devices: Vec<Device>,
    /// Whether an adapter is discovering, for this service or another program.
    pub discovering: bool,
    /// Whether the radios are blocked. `None` when rfkill can't be read.
    pub rfkill: Option<Rfkill>,
    /// The pairing agent's question waiting for an answer, if any.
    pub request: Option<AgentRequest>,
}

/// A Bluetooth adapter, as BlueZ shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    /// Its address, which actions name it by.
    pub address: Address,
    /// The system's name for it.
    pub name: String,
    /// What to show: the user's name for it, or the system's.
    pub alias: String,
    /// Whether it's on.
    pub powered: bool,
    /// Whether it's discovering, for this service or another program.
    pub discovering: bool,
    /// Whether other devices can find it.
    pub discoverable: bool,
}

/// A device an adapter knows: paired with it, or seen while discovering.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "BlueZ's own flags, one field each"
)]
pub struct Device {
    /// Which device this is, which actions name it by.
    pub id: DeviceId,
    /// What to show: the user's name for it, its own name, or its address with dashes when it
    /// has neither.
    pub alias: String,
    /// The name the device gives itself; `None` for a device that gave none, which leaves an alias
    /// that's only its address.
    pub name: Option<String>,
    /// What kind of device it is, for its icon.
    pub kind: DeviceKind,
    /// Whether it's paired.
    pub paired: bool,
    /// Whether its pairing keys are stored, so it pairs again without asking.
    pub bonded: bool,
    /// Whether it may connect without asking.
    pub trusted: bool,
    /// Whether it's connected to the adapter.
    pub connected: bool,
    /// Whether its connections are refused.
    pub blocked: bool,
    /// Its battery's charge in percent, from 0 to 100, while it's connected and reports one.
    pub battery: Option<u8>,
    /// Its signal strength in dBm, while an adapter is discovering and has heard it.
    pub rssi: Option<i16>,
}

/// What kind of device a device is, for its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "BluetoothDeviceKind")]
pub enum DeviceKind {
    /// A computer.
    Computer,
    /// A phone.
    Phone,
    /// A headset, with a microphone.
    Headset,
    /// Headphones, without a microphone.
    Headphones,
    /// Other audio: speakers, car kits, sound cards.
    Speaker,
    /// A keyboard.
    Keyboard,
    /// A mouse or another pointer.
    Mouse,
    /// A game controller.
    Gaming,
    /// A tablet.
    Tablet,
    /// A camera.
    Camera,
    /// A printer or a scanner.
    Printer,
    /// A display.
    Display,
    /// Anything else, or a device that doesn't say.
    Other,
}

impl DeviceKind {
    /// The kind of device for one of BlueZ's icon names, such as `audio-headset`.
    pub(crate) fn from_icon(icon: &str) -> Self {
        match icon {
            "computer" => Self::Computer,
            "phone" => Self::Phone,
            "audio-headset" => Self::Headset,
            "audio-headphones" => Self::Headphones,
            "audio-card" => Self::Speaker,
            "input-keyboard" => Self::Keyboard,
            "input-mouse" => Self::Mouse,
            "input-gaming" => Self::Gaming,
            "input-tablet" => Self::Tablet,
            "camera-photo" | "camera-video" => Self::Camera,
            "printer" | "scanner" => Self::Printer,
            "video-display" => Self::Display,
            _ => Self::Other,
        }
    }
}

/// Whether the Bluetooth radios are blocked, over all of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "BluetoothRfkill")]
pub struct Rfkill {
    /// Blocked by software, such as airplane mode; turning an adapter on lifts it when
    /// `can-unblock`.
    pub soft_blocked: bool,
    /// Blocked by a switch or the firmware; no software can lift it.
    pub hard_blocked: bool,
    /// Whether the shell may lift a soft block.
    pub can_unblock: bool,
}

/// A question of the pairing agent, waiting for an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRequest {
    /// What the answer names it by.
    pub id: RequestId,
    /// The device being paired.
    pub device: DeviceId,
    /// What to show for the device, its [`Device::alias`].
    pub alias: String,
    /// What's asked.
    pub kind: RequestKind,
}

/// What the pairing agent asks, and the answer each takes. Its `Debug` doesn't show a passkey or
/// PIN code, so they can't reach a log.
#[derive(Clone, PartialEq, Eq)]
pub enum RequestKind {
    /// Whether this passkey is the one the device shows: `Accept` or `Reject`.
    Confirm {
        /// Six digits, from 0 to 999999, shown with leading zeros.
        passkey: u32,
    },
    /// Whether the device, which can't show a code, may pair: `Accept` or `Reject`.
    Authorize,
    /// Whether the device may use a service: `Accept` or `Reject`.
    AuthorizeService {
        /// The service's UUID.
        uuid: String,
    },
    /// The passkey the device shows: `Passkey`, or `Reject`.
    EnterPasskey,
    /// The PIN code for a device from before Bluetooth 2.1, often `0000`: `PinCode`, or `Reject`.
    EnterPinCode,
    /// A passkey to type on the device, such as a keyboard. No answer is needed; `Reject` cancels
    /// the pairing. Ends when the pairing does.
    DisplayPasskey {
        /// Six digits, from 0 to 999999, shown with leading zeros.
        passkey: u32,
        /// How many digits have been typed on the device so far.
        entered: u16,
    },
    /// A PIN code to type on the device. As for `DisplayPasskey`.
    DisplayPinCode {
        /// The code.
        pin_code: String,
    },
}

impl fmt::Debug for RequestKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Confirm { .. } => f.write_str("Confirm { passkey: <redacted> }"),
            Self::Authorize => f.write_str("Authorize"),
            Self::AuthorizeService { uuid } => f
                .debug_struct("AuthorizeService")
                .field("uuid", uuid)
                .finish(),
            Self::EnterPasskey => f.write_str("EnterPasskey"),
            Self::EnterPinCode => f.write_str("EnterPinCode"),
            Self::DisplayPasskey { entered, .. } => f
                .debug_struct("DisplayPasskey")
                .field("passkey", &format_args!("<redacted>"))
                .field("entered", entered)
                .finish(),
            Self::DisplayPinCode { .. } => f.write_str("DisplayPinCode { pin_code: <redacted> }"),
        }
    }
}

impl RequestKind {
    /// Whether this only shows something, rather than waiting for an answer.
    pub(crate) fn is_display(&self) -> bool {
        matches!(
            self,
            Self::DisplayPasskey { .. } | Self::DisplayPinCode { .. }
        )
    }
}

/// Something the shell does to an adapter or a device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Operation {
    /// Powering the adapter on.
    #[default]
    PowerOn,
    /// Powering the adapter off.
    PowerOff,
    /// Making the adapter visible to other devices, or hiding it.
    SetDiscoverable,
    /// Pairing, then trusting and connecting the paired device.
    Pair,
    /// Trusting or distrusting.
    Trust,
    /// Renaming an adapter.
    SetAlias,
    /// Refusing a device's connections.
    Block,
    /// Accepting a device's connections again.
    Unblock,
    /// Connecting a paired device.
    Connect,
    /// Disconnecting a device.
    Disconnect,
    /// Removing the device and its pairing.
    Forget,
}

impl Operation {
    /// Whether its calls differ by the value they carry, so one running doesn't stand for another.
    pub(crate) fn takes_value(self) -> bool {
        matches!(self, Self::SetAlias | Self::SetDiscoverable | Self::Trust)
    }
}

/// Why a call of the bluetooth service failed: BlueZ's error names grouped into what a person can
/// act on, after the reasons every service shares. `detail` is BlueZ's own text.
#[failure_reason(
    failed = "It didn't work, or BlueZ doesn't say why.",
    unavailable = "BlueZ isn't there, or went away meanwhile.",
    not_found = "The adapter or device the call names isn't there.",
    not_allowed = "BlueZ can't do it now: the adapter is off, the radio is blocked, or the policy refuses.",
    timed_out = "BlueZ or the device didn't answer in time.",
    invalid = "BlueZ can't use what the call asks."
)]
pub enum BluetoothFailureReason {
    /// The codes didn't match, or the device's keys changed.
    AuthenticationFailed,
    /// The user or the device refused the pairing.
    Rejected,
    /// The pairing was cancelled, or its question went unanswered. It is not a failure to show.
    Cancelled,
    /// The device didn't answer: it's off, out of range, or not accepting connections.
    Unreachable,
}

/// Sorts devices as [`BluetoothState::devices`] has them.
pub(crate) fn sort_devices(devices: &mut [Device]) {
    devices.sort_by_cached_key(|device| {
        (
            Reverse(device.connected),
            Reverse(device.paired || device.bonded),
            Reverse(device.name.is_some()),
            device.alias.to_lowercase(),
            device.id.device,
            device.id.adapter,
        )
    });
}

/// The most unpaired devices shown: a radio in range can announce thousands from random addresses.
const MAX_UNPAIRED: usize = 128;

/// Drops the weakest unpaired devices beyond [`MAX_UNPAIRED`]; paired, bonded and connected ones,
/// and one an operation runs on (`busy`), stay.
pub(crate) fn cap_unpaired(devices: &mut Vec<Device>, busy: &HashSet<DeviceId>) {
    let mut unpaired: Vec<(Reverse<Option<i16>>, DeviceId)> = devices
        .iter()
        .filter(|device| {
            !(device.paired || device.bonded || device.connected || busy.contains(&device.id))
        })
        .map(|device| (Reverse(device.rssi), device.id))
        .collect();
    if unpaired.len() <= MAX_UNPAIRED {
        return;
    }
    unpaired.sort_unstable();
    let dropped: HashSet<DeviceId> = unpaired
        .into_iter()
        .skip(MAX_UNPAIRED)
        .map(|(_, id)| id)
        .collect();
    devices.retain(|device| !dropped.contains(&device.id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn a_passkey_or_pin_code_is_not_in_the_debug_output() {
        use crate::agent::Answer;
        let shown = [
            format!("{:?}", RequestKind::Confirm { passkey: 123_456 }),
            format!(
                "{:?}",
                RequestKind::DisplayPasskey {
                    passkey: 123_456,
                    entered: 2
                }
            ),
            format!(
                "{:?}",
                RequestKind::DisplayPinCode {
                    pin_code: "123456".into()
                }
            ),
            format!("{:?}", Answer::Passkey(123_456)),
            format!("{:?}", Answer::PinCode("123456".into())),
        ];
        for text in shown {
            assert!(!text.contains("123456"), "{text}");
            assert!(text.contains("redacted"), "{text}");
        }
    }

    const ADAPTER: Address = Address([0, 0x1a, 0x7d, 0xda, 0x71, 0x13]);

    fn device(last: u8, alias: &str) -> Device {
        Device {
            id: DeviceId {
                adapter: ADAPTER,
                device: Address([0xaa, 0, 0, 0, 0, last]),
            },
            alias: alias.into(),
            name: Some(alias.into()),
            kind: DeviceKind::Other,
            paired: false,
            bonded: false,
            trusted: false,
            connected: false,
            blocked: false,
            battery: None,
            rssi: None,
        }
    }

    #[test]
    fn only_the_strongest_unpaired_devices_are_shown_and_the_paired_ones_always() {
        let mut devices: Vec<Device> = (0..=u8::MAX)
            .map(|last| {
                let mut device = device(last, "d");
                device.rssi = Some(-i16::from(last));
                device.paired = last == u8::MAX;
                device
            })
            .collect();
        cap_unpaired(&mut devices, &HashSet::new());
        assert_eq!(devices.len(), MAX_UNPAIRED + 1);
        let weakest_kept = devices
            .iter()
            .filter(|device| !device.paired)
            .filter_map(|device| device.rssi)
            .min();
        assert_eq!(weakest_kept, Some(-127));
        assert!(
            devices.iter().any(|device| device.paired),
            "the paired one stays"
        );
    }

    #[test]
    fn an_address_reads_in_either_case_and_writes_in_upper_case() {
        let address: Address = "00:1a:7D:dA:71:13".parse().unwrap();
        assert_eq!(address, ADAPTER);
        assert_eq!(address.to_string(), "00:1A:7D:DA:71:13");
    }

    #[test]
    fn what_isnt_six_hex_bytes_isnt_an_address() {
        for text in [
            "",
            "00:1A:7D:DA:71",
            "00:1A:7D:DA:71:13:00",
            "00:1A:7D:DA:71:1",
            "00:1A:7D:DA:71:131",
            "00-1A-7D-DA-71-13",
            "00:1A:7D:DA:71:+1",
            "00:1A:7D:DA:71:G1",
            "00:1A:7D:DA:71:13:",
        ] {
            assert_matches!(text.parse::<Address>(), Err(Error::InvalidAddress(_)));
        }
    }

    #[test]
    fn devices_are_connected_then_paired_then_named_then_by_alias() {
        let mut nameless = device(1, "AA-00-00-00-00-01");
        nameless.name = None;
        let mut connected = device(2, "zebra headset");
        connected.paired = true;
        connected.connected = true;
        let mut paired = device(3, "Yak keyboard");
        paired.paired = true;
        let mut bonded = device(4, "xylophone");
        bonded.bonded = true;
        let mut devices = vec![
            device(5, "beta"),
            nameless,
            paired,
            device(6, "Alpha"),
            bonded,
            connected,
        ];
        sort_devices(&mut devices);
        let aliases: Vec<&str> = devices.iter().map(|device| device.alias.as_str()).collect();
        assert_eq!(
            aliases,
            [
                "zebra headset",
                "xylophone",
                "Yak keyboard",
                "Alpha",
                "beta",
                "AA-00-00-00-00-01"
            ]
        );
    }

    #[test]
    fn devices_with_the_same_alias_keep_an_order_by_address() {
        let mut devices = vec![device(9, "twin"), device(3, "twin"), device(5, "twin")];
        sort_devices(&mut devices);
        let last: Vec<u8> = devices.iter().map(|device| device.id.device.0[5]).collect();
        assert_eq!(last, [3, 5, 9]);
    }

    #[test]
    fn bluez_icon_names_map_to_kinds() {
        assert_eq!(DeviceKind::from_icon("audio-headset"), DeviceKind::Headset);
        assert_eq!(
            DeviceKind::from_icon("audio-headphones"),
            DeviceKind::Headphones
        );
        assert_eq!(DeviceKind::from_icon("audio-card"), DeviceKind::Speaker);
        assert_eq!(DeviceKind::from_icon("input-gaming"), DeviceKind::Gaming);
        assert_eq!(DeviceKind::from_icon("camera-video"), DeviceKind::Camera);
        assert_eq!(DeviceKind::from_icon("network-wireless"), DeviceKind::Other);
        assert_eq!(DeviceKind::from_icon(""), DeviceKind::Other);
    }
}
