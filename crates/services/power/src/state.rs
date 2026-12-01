//! The published state: plain data, with UPower's numbers turned into enums. Reading it from the
//! daemons is `upower.rs`'s and `profiles.rs`'s.

use std::fmt;
use std::time::Duration;

use atria_core::definition::Shape;
use atria_lease::Held;
use serde::{Deserialize, Serialize};

/// The power service's state, one part per daemon. A part is `None` while its daemon isn't on the
/// bus or hasn't answered; while the service is available, at least one daemon is on the bus.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PowerState {
    /// What UPower reports: the power source and every battery.
    pub batteries: Option<Batteries>,
    /// The power profile, from power-profiles-daemon or a daemon with its interface (tlp-pd,
    /// tuned-ppd).
    pub profiles: Option<Profiles>,
    /// The lease on the power profile, while one is held ([`LeaseProfile`](crate::LeaseProfile));
    /// it ends by restoring the profile it found, unless someone else changed the profile
    /// meanwhile.
    pub profile_lease: Option<Held>,
}

/// UPower's part of the state.
#[derive(Debug, Clone, PartialEq)]
pub struct Batteries {
    /// Whether the computer runs on battery, as UPower's `OnBattery`: no line power is online and
    /// a battery discharges.
    pub on_battery: bool,
    /// UPower's summary of the batteries that power the computer, its `DisplayDevice`: what a bar
    /// shows. `None` without such a battery, as on a desktop.
    pub summary: Option<Charge>,
    /// Every device with a battery: the computer's batteries and UPS first, then peripherals such
    /// as mice, keyboards, and headsets, each group by [`Device::id`]. Line power and empty
    /// battery bays are left out.
    pub devices: Vec<Device>,
}

/// A battery's charge, or the summary of several.
#[derive(Debug, Clone, PartialEq)]
pub struct Charge {
    /// From 0 to 100. A device that reports only a coarse level has UPower's estimate of it.
    pub percentage: f64,
    /// Whether it charges.
    pub state: ChargeState,
    /// UPower's estimate of the time until empty while discharging; `None` while it has none.
    pub time_to_empty: Option<Duration>,
    /// UPower's estimate of the time until full while charging; `None` while it has none.
    pub time_to_full: Option<Duration>,
    /// The power the battery takes in while charging or gives out while discharging, in watts, as
    /// UPower reports it; 0 while it doesn't know.
    pub energy_rate: f64,
    /// The energy in the battery now, in watt-hours (UPower's `Energy`); 0 while it doesn't know.
    pub energy: f64,
    /// The energy when full, in watt-hours (UPower's `EnergyFull`); 0 while it doesn't know.
    pub energy_full: f64,
    /// How much of its design capacity the battery still holds: `EnergyFull` over
    /// `EnergyFullDesign`, from 0 to 1; 0 while either is unknown.
    pub health: f64,
    /// The icon UPower picks for the level and state, such as `battery-good-charging-symbolic`.
    pub icon_name: String,
    /// How low it is, by UPower's thresholds: what a warning is shown for.
    pub warning_level: WarningLevel,
}

/// Whether a battery charges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "PowerChargeState")]
pub enum ChargeState {
    /// UPower doesn't say.
    #[default]
    Unknown,
    /// Taking charge.
    Charging,
    /// Discharging: the device runs on it.
    Discharging,
    /// Out of charge.
    Empty,
    /// Fully charged.
    Full,
    /// Plugged in, but not charging yet, as with a charge limit.
    PendingCharge,
    /// Plugged in, but about to discharge.
    PendingDischarge,
}

impl ChargeState {
    pub(crate) fn from_upower(value: u32) -> Self {
        match value {
            1 => Self::Charging,
            2 => Self::Discharging,
            3 => Self::Empty,
            4 => Self::Full,
            5 => Self::PendingCharge,
            6 => Self::PendingDischarge,
            _ => Self::Unknown,
        }
    }
}

/// How low a battery is, by UPower's thresholds: what to warn about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Shape)]
#[shape(name = "PowerWarningLevel")]
pub enum WarningLevel {
    /// No warning.
    #[default]
    None,
    /// A UPS runs on battery.
    Discharging,
    /// Low.
    Low,
    /// Critically low.
    Critical,
    /// So low that UPower is about to hibernate or power off.
    Action,
}

impl WarningLevel {
    pub(crate) fn from_upower(value: u32) -> Self {
        match value {
            2 => Self::Discharging,
            3 => Self::Low,
            4 => Self::Critical,
            5 => Self::Action,
            _ => Self::None,
        }
    }
}

/// A device with a battery.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// Which device it is, for keeping a row while it changes.
    pub id: DeviceId,
    /// What kind of device it is.
    pub kind: DeviceKind,
    /// Its model as UPower names it: a battery's model number, a peripheral's product name. May be
    /// empty.
    pub model: String,
    /// Its charge.
    pub charge: Charge,
}

/// UPower's object path for a device, such as `/org/freedesktop/UPower/devices/battery_BAT0`: made
/// from the kernel's device, so it stays the same while the device stays.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub String);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What kind of device a battery is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "PowerDeviceKind")]
pub enum DeviceKind {
    /// A battery that powers the computer.
    Battery,
    /// An uninterruptible power supply.
    Ups,
    /// A display.
    Monitor,
    /// A mouse.
    Mouse,
    /// A keyboard.
    Keyboard,
    /// A personal digital assistant.
    Pda,
    /// A phone.
    Phone,
    /// A media player.
    MediaPlayer,
    /// A tablet.
    Tablet,
    /// A computer.
    Computer,
    /// A game controller.
    GamingInput,
    /// A stylus.
    Pen,
    /// A touchpad.
    Touchpad,
    /// A modem.
    Modem,
    /// A network device.
    Network,
    /// A headset.
    Headset,
    /// Speakers.
    Speakers,
    /// Headphones.
    Headphones,
    /// A video device.
    Video,
    /// Another audio device.
    OtherAudio,
    /// A remote control.
    RemoteControl,
    /// A printer.
    Printer,
    /// A scanner.
    Scanner,
    /// A camera.
    Camera,
    /// A wearable.
    Wearable,
    /// A toy.
    Toy,
    /// A Bluetooth device UPower knows no more about.
    BluetoothGeneric,
    /// Anything else.
    Other,
}

impl DeviceKind {
    /// The kind for UPower's `Type`; `None` for line power, which has no battery.
    pub(crate) fn from_upower(value: u32) -> Option<Self> {
        Some(match value {
            1 => return None,
            2 => Self::Battery,
            3 => Self::Ups,
            4 => Self::Monitor,
            5 => Self::Mouse,
            6 => Self::Keyboard,
            7 => Self::Pda,
            8 => Self::Phone,
            9 => Self::MediaPlayer,
            10 => Self::Tablet,
            11 => Self::Computer,
            12 => Self::GamingInput,
            13 => Self::Pen,
            14 => Self::Touchpad,
            15 => Self::Modem,
            16 => Self::Network,
            17 => Self::Headset,
            18 => Self::Speakers,
            19 => Self::Headphones,
            20 => Self::Video,
            21 => Self::OtherAudio,
            22 => Self::RemoteControl,
            23 => Self::Printer,
            24 => Self::Scanner,
            25 => Self::Camera,
            26 => Self::Wearable,
            27 => Self::Toy,
            28 => Self::BluetoothGeneric,
            _ => Self::Other,
        })
    }

    /// Whether it powers the computer, so it's listed first.
    pub(crate) fn powers_the_computer(self) -> bool {
        matches!(self, Self::Battery | Self::Ups)
    }
}

/// The power profile's part of the state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profiles {
    /// The profile in effect.
    pub active: ProfileName,
    /// The profiles this computer offers, in the daemon's order: power-profiles-daemon offers
    /// `power-saver` and `balanced`, and `performance` where a driver supports it.
    pub available: Vec<ProfileName>,
    /// Why the `performance` profile runs slower than it should, as the daemon names it, such as
    /// `lap-detected` or `high-operating-temperature`; `None` while it doesn't.
    pub performance_degraded: Option<String>,
}

/// A power profile's name as the daemon has it, such as `balanced`; actions name a profile by it.
/// It serialises because the lease saves it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProfileName(pub String);

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_numbers_take_the_neutral_value() {
        assert_eq!(ChargeState::from_upower(0), ChargeState::Unknown);
        assert_eq!(ChargeState::from_upower(4), ChargeState::Full);
        assert_eq!(ChargeState::from_upower(99), ChargeState::Unknown);
        assert_eq!(WarningLevel::from_upower(0), WarningLevel::None);
        assert_eq!(WarningLevel::from_upower(1), WarningLevel::None);
        assert_eq!(WarningLevel::from_upower(4), WarningLevel::Critical);
        assert_eq!(WarningLevel::from_upower(99), WarningLevel::None);
        assert_eq!(DeviceKind::from_upower(0), Some(DeviceKind::Other));
        assert_eq!(DeviceKind::from_upower(5), Some(DeviceKind::Mouse));
        assert_eq!(DeviceKind::from_upower(99), Some(DeviceKind::Other));
    }

    #[test]
    fn line_power_has_no_kind() {
        assert_eq!(DeviceKind::from_upower(1), None);
    }

    #[test]
    fn warning_levels_rise_with_urgency() {
        assert!(WarningLevel::Low < WarningLevel::Critical);
        assert!(WarningLevel::Critical < WarningLevel::Action);
        assert!(WarningLevel::None < WarningLevel::Low);
    }
}
