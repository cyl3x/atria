//! What the `Bluetooth` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`BluetoothState`] onto them, its actions and its activities.

use std::fmt;

use atria_core::Secret;
use atria_core::definition::{Action, Activity, Project, Shape, View};

use crate::state::RequestKind;
use crate::state::Rfkill;
use crate::{Adapter, AgentRequest, BluetoothState, Device, DeviceId, DeviceKind, RequestId};

/// A Bluetooth adapter: the computer's own radio.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct BluetoothAdapter {
    /// Its address, such as `AA:BB:CC:DD:EE:FF`, which `Bluetooth.set-powered` takes and
    /// `BluetoothDevice.adapter-id` names.
    pub id: String,
    /// The system's name for it.
    pub name: String,
    /// What to show: the user's name for it, or the system's.
    pub alias: String,
    /// Whether it's on.
    pub powered: bool,
    /// Whether it's discovering, for the shell or another program.
    pub discovering: bool,
    /// Whether other devices can find it.
    pub discoverable: bool,
}

/// A device an adapter knows: paired with it, or found while discovering.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "BluetoothDevice")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "BlueZ's own flags, one field each"
)]
pub struct BluetoothDevice {
    /// Which device this is, with which adapter: `ADAPTER/DEVICE` addresses. The device actions
    /// take it.
    pub id: String,
    /// Its adapter's `id`.
    pub adapter_id: String,
    /// Its own address.
    pub address: String,
    /// What to show: the user's name for it, its own name, or its address.
    pub alias: String,
    /// The name it gives itself; meaningful while `has-name`, else its alias is only its address.
    #[shape(has_doc = "Whether the device gave itself a name; `name` is meaningful only then.")]
    pub name: Option<String>,
    /// What kind of device it is, for its icon.
    pub kind: DeviceKind,
    /// Whether it is paired.
    pub paired: bool,
    /// Whether its pairing keys are stored, so it pairs again without asking.
    pub bonded: bool,
    /// Whether it may connect without asking.
    pub trusted: bool,
    /// Whether it is connected.
    pub connected: bool,
    /// Whether its connections are refused.
    pub blocked: bool,
    /// Its battery's charge, 0 to 1, while it's connected and reports one; meaningful while
    /// `has-battery`.
    #[shape(has_doc = "Whether the device reports a charge; `battery` is meaningful only then.")]
    pub battery: Option<f64>,
    /// Its signal strength in dBm, such as -60, while discovering; meaningful while `has-rssi`.
    #[shape(has_doc = "Whether an adapter has heard the device; `rssi` is meaningful only then.")]
    pub rssi: Option<i32>,
}

/// What pairing asks, and how to answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum BluetoothRequestKind {
    /// Whether `passkey` is the one the device shows: `accept` or `reject`.
    Confirm,
    /// Whether the device, which can't show a code, may pair: `accept` or `reject`.
    #[default]
    Authorize,
    /// Whether the device may use the service `uuid`: `accept` or `reject`.
    AuthorizeService,
    /// The passkey the device shows: `enter-passkey`, or `reject`.
    EnterPasskey,
    /// The PIN code of an older device, often `0000`: `enter-pin-code`, or `reject`.
    EnterPinCode,
    /// Type `passkey` on the device, such as a keyboard; `entered` digits are typed so far. Needs
    /// no answer and ends with the pairing; `reject` cancels it.
    DisplayPasskey,
    /// Type `pin-code` on the device. As for `display-passkey`.
    DisplayPinCode,
}

/// A question pairing asks the user.
// Its `Debug` doesn't show a passkey or PIN code, so they can't reach a log.
#[derive(Clone, Default, PartialEq, Shape)]
pub struct BluetoothRequest {
    /// What the answer names it by.
    pub id: String,
    /// The id of the device being paired, as in `BluetoothDevice.id`.
    pub device_id: String,
    /// What to show for the device.
    pub alias: String,
    /// What the request asks for.
    pub kind: BluetoothRequestKind,
    /// For `confirm` and `display-passkey`: six digits, with leading zeros.
    pub passkey: String,
    /// For `display-passkey`: how many digits are typed on the device so far.
    pub entered: u16,
    /// For `display-pin-code`: the code to type.
    pub pin_code: String,
    /// For `authorize-service`: the service's UUID.
    pub uuid: String,
}

impl fmt::Debug for BluetoothRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BluetoothRequest")
            .field("id", &self.id)
            .field("device_id", &self.device_id)
            .field("alias", &self.alias)
            .field("kind", &self.kind)
            .field("passkey", &format_args!("<redacted>"))
            .field("entered", &self.entered)
            .field("pin_code", &format_args!("<redacted>"))
            .field("uuid", &self.uuid)
            .finish()
    }
}

/// Bluetooth, from the bluetooth service on BlueZ: adapters, devices, pairing, and whether the
/// radio is blocked.
///
/// Discovery, finding devices to pair, takes airtime from Bluetooth audio: it runs on every adapter
/// that's on while a counting window places `BluetoothDiscovery {}`, such as the panel that lists
/// the devices. Without one, the adapters, devices and radio blocks are followed only while a
/// counting window reads them, and nothing discovers.
///
/// Pairing may ask the user something, which the shell can answer only while a `Logic` window
/// places `BluetoothPairingAgent {}`: `Bluetooth.request` while `has-request`, answered with
/// `accept`, `reject`, `enter-passkey`, or `enter-pin-code`, as its kind says. Without one BlueZ
/// has no agent from this shell, and a pairing that needs a question fails.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Bluetooth",
    availability,
    available_doc = "Whether the service reaches BlueZ with an adapter; the rest is empty while it doesn't."
)]
pub struct BluetoothView {
    /// Every adapter, keyed by `id`, the default one first.
    #[view(key = id, watched)]
    pub adapters: Vec<BluetoothAdapter>,
    /// The first of `adapters`, powered or not: the one to show; meaningful while `has-adapter`.
    #[view(
        watched,
        has_doc = "Whether there is an adapter; `adapter` is meaningful only then."
    )]
    pub adapter: Option<BluetoothAdapter>,
    /// Every adapter's devices, keyed by `id`: connected first, then paired, then those with a
    /// name. Of the devices seen while discovering and not paired, the 128 strongest show.
    #[view(key = id, watched)]
    pub devices: Vec<BluetoothDevice>,
    /// Whether an adapter is discovering, for the shell or another program.
    #[view(watched)]
    pub discovering: bool,
    /// Whether the radios are blocked; meaningful while `has-rfkill`.
    #[view(
        watched,
        has_doc = "Whether the radios' block can be read; `rfkill` is meaningful only then."
    )]
    pub rfkill: Option<Rfkill>,
    /// Pairing's question waiting for an answer; meaningful while `has-request`. Empty unless a
    /// `Logic` window places `BluetoothPairingAgent`.
    #[view(
        activity = BluetoothPairingAgent,
        has_doc = "Whether pairing has a question waiting; `request` is meaningful only then."
    )]
    pub request: Option<BluetoothRequest>,
}

impl Project<BluetoothState> for BluetoothView {
    fn project(state: &BluetoothState, (): &()) -> Self {
        Self {
            adapters: state.adapters.iter().map(adapter).collect(),
            adapter: state.adapters.first().map(adapter),
            devices: state.devices.iter().map(device_row).collect(),
            discovering: state.discovering,
            rfkill: state.rfkill,
            request: state.request.as_ref().map(request),
        }
    }
}

/// Turns the adapter `adapter-id` on or off (`powered`); on lifts a soft rfkill block first, where
/// it may. It does nothing when the adapter is as asked, and a refusal (a radio that is blocked
/// and can't be lifted included, which `Bluetooth.rfkill` shows) is logged at `warn` with BlueZ's
/// text; the adapter's `powered` shows the state.
#[derive(Debug, Action)]
#[action(setter, target = adapter_id)]
pub struct SetPowered {
    /// The adapter's `BluetoothAdapter.id`.
    pub adapter_id: String,
    /// Whether it's to be on.
    pub powered: bool,
}

/// Makes the adapter `adapter-id` visible to other devices, or hides it (`discoverable`). The
/// adapter must be on: BlueZ refuses otherwise, which is logged at `warn` with BlueZ's text. It
/// does nothing when the adapter is as asked. Visibility ends by itself after BlueZ's
/// `DiscoverableTimeout` (180 seconds unless the system says otherwise); the adapter's
/// `discoverable` shows what BlueZ reports.
#[derive(Debug, Action)]
#[action(setter, target = adapter_id)]
pub struct SetDiscoverable {
    /// The adapter's `BluetoothAdapter.id`.
    pub adapter_id: String,
    /// Whether it's to be visible.
    pub discoverable: bool,
}

/// Renames the adapter `adapter-id` to `alias`, which BlueZ keeps across restarts. An empty
/// `alias` restores the system's name. BlueZ cuts a longer one to 247 bytes and refuses it only
/// when the cut splits a character, which the log shows.
#[derive(Debug, Action)]
#[action(setter, target = adapter_id)]
pub struct SetAlias {
    /// The adapter's `BluetoothAdapter.id`.
    pub adapter_id: String,
    /// The name to show for it.
    pub alias: String,
}

/// Refuses the connections of the device `device-id`, or accepts them again (`blocked`). Blocking
/// a connected device disconnects it.
#[derive(Debug, Action)]
#[action(setter, target = device_id)]
pub struct SetBlocked {
    /// The device's `BluetoothDevice.id`.
    pub device_id: String,
    /// Whether its connections are to be refused.
    pub blocked: bool,
}

/// Pairs with the device `device-id`, then trusts and connects it. Its attempt (`pair-attempt`) is
/// `busy` through the whole pairing, the questions of `Bluetooth.request` included, then `done`,
/// or `failed` with a `BluetoothFailureReason`. A pairing the person cancelled ends `failed` as
/// `cancelled`, which is not an error to show.
#[derive(Debug, Action)]
#[action(command, target = device_id, attempt)]
pub struct Pair {
    /// The device's `BluetoothDevice.id`.
    pub device_id: String,
}

/// Trusts the device `device-id`, so it may connect without asking, or distrusts it (`trusted`).
#[derive(Debug, Action)]
#[action(setter, target = device_id)]
pub struct SetTrusted {
    /// The device's `BluetoothDevice.id`.
    pub device_id: String,
    /// Whether it's to be trusted.
    pub trusted: bool,
}

/// Connects the paired device `device-id`, or disconnects it (`connected`). A device that is as
/// asked already is done at once. Its attempt (`set-connected-attempt`) is `busy` while BlueZ
/// connects or disconnects, then `done`, or `failed` with a `BluetoothFailureReason`.
#[derive(Debug, Action)]
#[action(setter, target = device_id, attempt)]
pub struct SetConnected {
    /// The device's `BluetoothDevice.id`.
    pub device_id: String,
    /// Whether it's to be connected.
    pub connected: bool,
}

/// Removes the device `device-id` and its pairing.
#[derive(Debug, Action)]
#[action(command)]
pub struct Forget {
    /// The device's `BluetoothDevice.id`.
    pub device_id: String,
}

/// Answers yes to the question `request-id`, or closes a code shown.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct Accept {
    /// The request's `BluetoothRequest.id`.
    pub request_id: String,
}

/// Answers no to the question `request-id`, or cancels the pairing of a code shown.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct Reject {
    /// The request's `BluetoothRequest.id`.
    pub request_id: String,
}

/// Answers the question `request-id` with `passkey`, the passkey the device shows, up to six
/// digits. Anything else is ignored and the question stays open.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct EnterPasskey {
    /// The request's `BluetoothRequest.id`.
    pub request_id: String,
    /// The digits as typed.
    pub passkey: Secret,
}

/// Answers the question `request-id` with `pin-code`, 1 to 16 ASCII characters. Anything else is
/// ignored and the question stays open.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct EnterPinCode {
    /// The request's `BluetoothRequest.id`.
    pub request_id: String,
    /// The code as typed.
    pub pin_code: Secret,
}

/// Makes the shell BlueZ's pairing agent while it exists: pairing's questions, from this shell
/// or from a device that starts a pairing, show in `Bluetooth.request`. Place it with the dialog
/// that shows them.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct BluetoothPairingAgent;

/// Discovers devices while it exists: every adapter that's on looks for devices to pair, one that
/// comes or is turned on meanwhile too. Place it where the device list is, so that discovery ends
/// with it.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
pub struct BluetoothDiscovery;

/// A device id as `BluetoothDevice.id` shows it: `ADAPTER/DEVICE`.
pub(crate) fn device_id(text: &str) -> Option<DeviceId> {
    let (adapter, device) = text.split_once('/')?;
    Some(DeviceId {
        adapter: adapter.parse().ok()?,
        device: device.parse().ok()?,
    })
}

/// The request a `BluetoothRequest.id` names.
pub(crate) fn request_id(text: &str) -> Option<RequestId> {
    Some(RequestId(text.parse().ok()?))
}

/// A passkey as typed: up to six digits, surrounding spaces ignored. Anything else is no passkey,
/// so the question stays open for another try.
pub(crate) fn passkey(typed: &str) -> Option<u32> {
    let digits = typed.trim();
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn adapter(adapter: &Adapter) -> BluetoothAdapter {
    BluetoothAdapter {
        id: adapter.address.to_string(),
        name: adapter.name.clone(),
        alias: adapter.alias.clone(),
        powered: adapter.powered,
        discovering: adapter.discovering,
        discoverable: adapter.discoverable,
    }
}

fn device_row(device: &Device) -> BluetoothDevice {
    BluetoothDevice {
        id: device.id.to_string(),
        adapter_id: device.id.adapter.to_string(),
        address: device.id.device.to_string(),
        alias: device.alias.clone(),
        name: device.name.clone(),
        kind: device.kind,
        paired: device.paired,
        bonded: device.bonded,
        trusted: device.trusted,
        connected: device.connected,
        blocked: device.blocked,
        battery: device
            .battery
            .map(|percent| f64::from(percent.min(100)) / 100.0),
        rssi: device.rssi.map(i32::from),
    }
}

fn request(request: &AgentRequest) -> BluetoothRequest {
    let mut row = BluetoothRequest {
        id: request.id.to_string(),
        device_id: request.device.to_string(),
        alias: request.alias.clone(),
        ..BluetoothRequest::default()
    };
    match &request.kind {
        RequestKind::Confirm { passkey } => {
            row.kind = BluetoothRequestKind::Confirm;
            row.passkey = format!("{passkey:06}");
        }
        RequestKind::Authorize => row.kind = BluetoothRequestKind::Authorize,
        RequestKind::AuthorizeService { uuid } => {
            row.kind = BluetoothRequestKind::AuthorizeService;
            row.uuid.clone_from(uuid);
        }
        RequestKind::EnterPasskey => row.kind = BluetoothRequestKind::EnterPasskey,
        RequestKind::EnterPinCode => row.kind = BluetoothRequestKind::EnterPinCode,
        RequestKind::DisplayPasskey { passkey, entered } => {
            row.kind = BluetoothRequestKind::DisplayPasskey;
            row.passkey = format!("{passkey:06}");
            row.entered = *entered;
        }
        RequestKind::DisplayPinCode { pin_code } => {
            row.kind = BluetoothRequestKind::DisplayPinCode;
            row.pin_code.clone_from(pin_code);
        }
    }
    row
}
