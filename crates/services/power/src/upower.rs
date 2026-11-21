//! UPower's D-Bus API as the service reads it: the properties the mirror holds into plain data, and
//! the two method calls that name the objects to follow. Following UPower's name and keeping the
//! devices is the service's.

use std::time::Duration;

use atria_dbus::Props;
use zbus::names::UniqueName;
use zbus::{Connection, Message, ObjectPath, OwnedObjectPath};

use crate::state::{Charge, ChargeState, Device, DeviceId, DeviceKind, WarningLevel};

pub(crate) const UPOWER: &str = "org.freedesktop.UPower";
pub(crate) const UPOWER_PATH: &str = "/org/freedesktop/UPower";
pub(crate) const DEVICE: &str = "org.freedesktop.UPower.Device";

/// An object path of UPower's.
pub(crate) type Path = ObjectPath<'static>;

/// Whether a signal of UPower's says the list of devices changed. The argument's type changed
/// between UPower versions; the list is read again either way.
pub(crate) fn is_device_signal(message: &Message) -> bool {
    let header = message.header();
    let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
        return false;
    };
    interface.as_str() == UPOWER && matches!(member.as_str(), "DeviceAdded" | "DeviceRemoved")
}

/// The path of the display device, UPower's summary of the batteries that power the computer.
///
/// # Errors
///
/// zbus's error: UPower's error reply, a reply that doesn't decode, or a broken connection.
pub(crate) async fn display_device(
    connection: &Connection,
    owner: &UniqueName<'_>,
) -> zbus::Result<Path> {
    let path: OwnedObjectPath = connection
        .call_method(
            Some(owner),
            UPOWER_PATH,
            Some(UPOWER),
            "GetDisplayDevice",
            &(),
        )
        .await?
        .body()
        .deserialize()?;
    Ok(path.into_inner())
}

/// The paths of every device, the display device not among them.
///
/// # Errors
///
/// As for [`display_device`].
pub(crate) async fn devices(
    connection: &Connection,
    owner: &UniqueName<'_>,
) -> zbus::Result<Vec<Path>> {
    let paths: Vec<OwnedObjectPath> = connection
        .call_method(
            Some(owner),
            UPOWER_PATH,
            Some(UPOWER),
            "EnumerateDevices",
            &(),
        )
        .await?
        .body()
        .deserialize()?;
    Ok(paths.into_iter().map(OwnedObjectPath::into_inner).collect())
}

/// Whether the computer runs on battery, from the manager's properties.
pub(crate) fn on_battery(props: &Props) -> bool {
    props.get("OnBattery").unwrap_or_default()
}

/// The display device's charge, `None` when it isn't present: there's no battery that powers the
/// computer.
pub(crate) fn summary(props: &Props) -> Option<Charge> {
    props
        .get::<bool>("IsPresent")
        .unwrap_or_default()
        .then(|| charge(props))
}

/// A device as the state shows it, `None` for line power and for a battery that isn't present
/// (an empty bay).
pub(crate) fn device(path: &Path, props: &Props) -> Option<Device> {
    let kind = DeviceKind::from_upower(props.get("Type").unwrap_or_default())?;
    if !props.get::<bool>("IsPresent").unwrap_or_default() {
        return None;
    }
    Some(Device {
        id: DeviceId(path.as_str().to_owned()),
        kind,
        model: props.get("Model").unwrap_or_default(),
        charge: charge(props),
    })
}

fn charge(props: &Props) -> Charge {
    let energy_full = watts(props.get("EnergyFull").unwrap_or_default());
    let energy_full_design = watts(props.get("EnergyFullDesign").unwrap_or_default());
    Charge {
        percentage: percentage(props.get("Percentage").unwrap_or_default()),
        state: ChargeState::from_upower(props.get("State").unwrap_or_default()),
        time_to_empty: seconds(props.get("TimeToEmpty").unwrap_or_default()),
        time_to_full: seconds(props.get("TimeToFull").unwrap_or_default()),
        energy_rate: watts(props.get("EnergyRate").unwrap_or_default()),
        energy: watts(props.get("Energy").unwrap_or_default()),
        energy_full,
        health: if energy_full_design > 0.0 {
            (energy_full / energy_full_design).min(1.0)
        } else {
            0.0
        },
        icon_name: props.get("IconName").unwrap_or_default(),
        warning_level: WarningLevel::from_upower(props.get("WarningLevel").unwrap_or_default()),
    }
}

fn percentage(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 100.0)
    }
}

fn watts(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// UPower's time estimates are seconds, 0 while it has none.
fn seconds(value: i64) -> Option<Duration> {
    u64::try_from(value)
        .ok()
        .filter(|&seconds| seconds > 0)
        .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use zbus::Variant;

    use super::*;

    fn props<const N: usize>(entries: [(&str, Variant<'static>); N]) -> Props {
        Props::from_entries(entries)
    }

    fn path(path: &'static str) -> Path {
        ObjectPath::from_static_str(path).unwrap()
    }

    fn battery() -> Props {
        props([
            ("Type", Variant::from(2_u32)),
            ("IsPresent", Variant::from(true)),
            ("Model", Variant::from("5B10W51867")),
            ("Percentage", Variant::from(42.5_f64)),
            ("State", Variant::from(2_u32)),
            ("TimeToEmpty", Variant::from(5400_i64)),
            ("TimeToFull", Variant::from(0_i64)),
            ("EnergyRate", Variant::from(11.5_f64)),
            ("Energy", Variant::from(20.0_f64)),
            ("EnergyFull", Variant::from(40.0_f64)),
            ("EnergyFullDesign", Variant::from(50.0_f64)),
            ("IconName", Variant::from("battery-good-symbolic")),
            ("WarningLevel", Variant::from(1_u32)),
            ("UpdateTime", Variant::from(1_700_000_000_u64)),
        ])
    }

    #[test]
    fn a_battery_reads_its_charge_and_estimates() {
        let read = device(
            &path("/org/freedesktop/UPower/devices/battery_BAT0"),
            &battery(),
        );
        assert_eq!(
            read,
            Some(Device {
                id: DeviceId("/org/freedesktop/UPower/devices/battery_BAT0".into()),
                kind: DeviceKind::Battery,
                model: "5B10W51867".into(),
                charge: Charge {
                    percentage: 42.5,
                    state: ChargeState::Discharging,
                    time_to_empty: Some(Duration::from_mins(90)),
                    time_to_full: None,
                    energy_rate: 11.5,
                    energy: 20.0,
                    energy_full: 40.0,
                    health: 0.8,
                    icon_name: "battery-good-symbolic".into(),
                    warning_level: WarningLevel::None,
                },
            })
        );
    }

    #[test]
    fn line_power_and_empty_bays_are_left_out() {
        let line_power = props([
            ("Type", Variant::from(1_u32)),
            ("IsPresent", Variant::from(true)),
        ]);
        assert_eq!(device(&path("/ac"), &line_power), None);
        let empty = props([
            ("Type", Variant::from(2_u32)),
            ("IsPresent", Variant::from(false)),
            ("Percentage", Variant::from(0.0_f64)),
        ]);
        assert_eq!(device(&path("/bat1"), &empty), None);
    }

    #[test]
    fn missing_and_mistyped_properties_take_their_defaults() {
        let mouse = props([
            ("Type", Variant::from(5_u32)),
            ("IsPresent", Variant::from(true)),
            ("Percentage", Variant::from("full")),
            ("TimeToEmpty", Variant::from(-1_i64)),
        ]);
        let read = device(&path("/mouse"), &mouse).unwrap();
        assert_eq!(read.kind, DeviceKind::Mouse);
        assert_eq!(read.model, "");
        assert_eq!(read.charge.percentage, 0.0);
        assert_eq!(read.charge.state, ChargeState::Unknown);
        assert_eq!(read.charge.time_to_empty, None);
        assert_eq!(read.charge.energy_rate, 0.0);
        assert_eq!(read.charge.energy, 0.0);
        assert_eq!(read.charge.energy_full, 0.0);
        assert_eq!(read.charge.health, 0.0);
        assert_eq!(watts(-1.0), 0.0);
        assert_eq!(watts(f64::NAN), 0.0);
        assert_eq!(read.charge.warning_level, WarningLevel::None);
    }

    #[test]
    fn percentages_stay_between_0_and_100() {
        assert_eq!(percentage(-3.0), 0.0);
        assert_eq!(percentage(100.4), 100.0);
        assert_eq!(percentage(f64::NAN), 0.0);
        assert_eq!(percentage(57.0), 57.0);
    }

    #[test]
    fn the_summary_is_none_without_a_battery() {
        let desktop = props([
            ("Type", Variant::from(2_u32)),
            ("IsPresent", Variant::from(false)),
            ("Percentage", Variant::from(0.0_f64)),
        ]);
        assert_eq!(summary(&desktop), None);
        let laptop = props([
            ("IsPresent", Variant::from(true)),
            ("Percentage", Variant::from(8.0_f64)),
            ("State", Variant::from(2_u32)),
            ("WarningLevel", Variant::from(3_u32)),
        ]);
        let charge = summary(&laptop).unwrap();
        assert_eq!(charge.percentage, 8.0);
        assert_eq!(charge.warning_level, WarningLevel::Low);
    }
}
