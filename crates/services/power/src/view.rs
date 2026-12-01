//! What the `Power` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`PowerState`] onto them, its actions, its activity and its
//! event.

use std::time::Duration;

use atria_core::definition::{Action, Activity, Event, Project, Shape, View};
use atria_lease::Held;

use crate::PowerState;
use crate::state::{Charge, ChargeState, Device, DeviceKind, WarningLevel};

/// A battery's charge, or the summary of the computer's batteries.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct PowerCharge {
    /// How full, 0 empty to 1 full.
    pub level: f64,
    /// Whether it charges, discharges or is full.
    pub state: ChargeState,
    /// UPower's estimate while discharging; meaningful while `has-time-to-empty`.
    #[shape(
        has_doc = "Whether `time-to-empty` is known: it is meaningful only while this is true."
    )]
    pub time_to_empty: Option<Duration>,
    /// UPower's estimate while charging; meaningful while `has-time-to-full`.
    #[shape(
        has_doc = "Whether `time-to-full` is known: it is meaningful only while this is true."
    )]
    pub time_to_full: Option<Duration>,
    /// The power the battery takes in while charging or gives out while discharging, in watts;
    /// 0 while UPower doesn't know.
    pub energy_rate: f64,
    /// The energy in the battery now, in watt-hours; 0 while UPower doesn't know.
    pub energy: f64,
    /// The energy when full, in watt-hours; 0 while UPower doesn't know.
    pub energy_full: f64,
    /// How much of its design capacity the battery still holds, 0 to 1: `energy-full` over the
    /// design's; 0 while either is unknown.
    pub health: f64,
    /// The icon UPower picks for the level and state, such as `battery-good-charging-symbolic`:
    /// `Icons.icon` finds it.
    pub icon_name: String,
    /// How low the battery is, by UPower's thresholds.
    pub warning_level: WarningLevel,
}

/// A device with a battery: the computer's own, a UPS, or a peripheral such as a mouse.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct PowerDevice {
    /// UPower's object path; stable while the device stays.
    pub id: String,
    /// What the device is.
    pub kind: DeviceKind,
    /// Its model: a battery's model number, a peripheral's product name; may be empty.
    pub model: String,
    /// Its charge.
    pub charge: PowerCharge,
}

/// Batteries and the power profile, from the power service on UPower and power-profiles-daemon (or
/// a daemon with its interface, such as tlp-pd). Each daemon's part comes and goes with it: a
/// desktop may have profiles but no battery, a laptop with TLP a battery but no profiles.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Power",
    availability,
    available_doc = "Whether the service reaches UPower or a power profiles daemon; the rest is empty while it reaches neither."
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, one per property of the global"
)]
pub struct PowerView {
    /// Whether UPower answers: `on-battery`, `summary`, and `devices` are empty while it doesn't.
    /// True on a desktop without a battery; `has-summary` says whether a battery powers the
    /// computer.
    pub upower_available: bool,
    /// Whether the computer runs on battery.
    pub on_battery: bool,
    /// The computer's batteries together: what a bar shows.
    #[view(
        has_doc = "Whether a battery powers the computer, so `summary` means something; a desktop has none."
    )]
    pub summary: Option<PowerCharge>,
    /// Every device with a battery, keyed by `id`: the computer's batteries and UPS first, then
    /// peripherals, each group by `id`.
    #[view(key = id)]
    pub devices: Vec<PowerDevice>,
    /// Whether a power profiles daemon answers: `profile`, `profiles`, and
    /// `has-performance-degraded` are empty while it doesn't.
    pub profiles_available: bool,
    /// The power profile in effect, such as `balanced`.
    pub profile: String,
    /// The profiles this computer offers, in the daemon's order (`power-saver`, `balanced`, and
    /// `performance` where a driver supports it). The names are the daemon's own.
    pub profiles: Vec<String>,
    /// Why the `performance` profile runs slower than it should, such as `lap-detected`;
    /// meaningful while `has-performance-degraded`.
    #[view(has_doc = "Whether the `performance` profile runs slower than it should.")]
    pub performance_degraded: Option<String>,
    /// Whether a lease holds the profile: `lease-profile` was called and neither `release-profile`,
    /// its end, nor a change of the profile by anyone else has ended it.
    pub profile_leased: bool,
    /// When the lease ends, in seconds since the Unix epoch (`Clock.now`'s unit); meaningful while
    /// `has-profile-lease-end`.
    #[view(has_doc = "Whether the lease ends by itself: it was taken with a duration.")]
    pub profile_lease_end: Option<f64>,
}

impl Project<PowerState> for PowerView {
    fn project(state: &PowerState, (): &()) -> Self {
        let batteries = state.batteries.as_ref();
        let profiles = state.profiles.as_ref();
        Self {
            upower_available: batteries.is_some(),
            on_battery: batteries.is_some_and(|batteries| batteries.on_battery),
            summary: batteries
                .and_then(|batteries| batteries.summary.as_ref())
                .map(charge),
            devices: batteries
                .map(|batteries| batteries.devices.iter().map(device).collect())
                .unwrap_or_default(),
            profiles_available: profiles.is_some(),
            profile: profiles
                .map(|profiles| profiles.active.0.clone())
                .unwrap_or_default(),
            profiles: profiles
                .map(|profiles| {
                    profiles
                        .available
                        .iter()
                        .map(|name| name.0.clone())
                        .collect()
                })
                .unwrap_or_default(),
            performance_degraded: profiles
                .and_then(|profiles| profiles.performance_degraded.clone()),
            profile_leased: state.profile_lease.is_some(),
            profile_lease_end: state.profile_lease.as_ref().and_then(Held::ends_at_seconds),
        }
    }
}

/// Makes `profile`, one of `profiles`, the one in effect. A name the daemon doesn't offer is
/// dropped.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetProfile {
    /// The profile.
    pub profile: String,
}

/// Holds `profile`, one of `profiles`, for `duration`, or until `release-profile` when it is 0.
/// When the lease ends, the profile found when it began comes back, unless the profile is another
/// one by then: a change by anyone else, `set-profile` included, ends the lease and wins. A lease
/// taken over a lease goes back to the first one's profile. The lease survives a restart of the
/// shell, which resumes it.
#[derive(Debug, Action)]
#[action(command)]
pub struct LeaseProfile {
    /// The profile.
    pub profile: String,
    /// How long to hold it, 0 until released.
    pub duration: Duration,
}

/// Ends the lease now; does nothing without one.
#[derive(Debug, Action)]
#[action(command)]
pub struct ReleaseProfile;

/// Warns about a low battery while it exists: the `power-battery-low` handlers of the windows
/// are called for these levels, also while every bar is hidden.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct PowerBatteryAlert {
    /// The charges, as fractions from 0 to 1, to warn at; the service warns for the union of
    /// every element's list.
    #[join(union)]
    pub levels: Vec<f64>,
}

/// The computer's battery is discharging and its charge is below one of the levels of a
/// `PowerBatteryAlert`: `level` is the lowest it is below, as in `PowerBatteryAlert.levels`. It is
/// sent once per crossing, and also when the battery is already below a level at the first reading
/// or when the level is first wanted. A level is armed again when the battery charges or rises 2
/// percentage points above it.
#[derive(Debug, Event)]
pub struct BatteryLow {
    /// The level, as it is in `PowerBatteryAlert.levels`.
    pub level: f64,
}

fn charge(charge: &Charge) -> PowerCharge {
    PowerCharge {
        level: charge.percentage.clamp(0.0, 100.0) / 100.0,
        state: charge.state,
        time_to_empty: charge.time_to_empty,
        time_to_full: charge.time_to_full,
        energy_rate: charge.energy_rate,
        energy: charge.energy,
        energy_full: charge.energy_full,
        health: charge.health.clamp(0.0, 1.0),
        icon_name: charge.icon_name.clone(),
        warning_level: charge.warning_level,
    }
}

fn device(device: &Device) -> PowerDevice {
    PowerDevice {
        id: device.id.0.clone(),
        kind: device.kind,
        model: device.model.clone(),
        charge: charge(&device.charge),
    }
}

#[cfg(test)]
mod tests {
    use atria_core::definition::{Service as _, Value, check_generated};
    use atria_test_support::Properties;

    use super::*;
    use crate::Power;
    use crate::state::{Batteries, DeviceId, ProfileName, Profiles};

    fn charge_of(percentage: f64) -> Charge {
        Charge {
            percentage,
            state: ChargeState::Discharging,
            time_to_empty: Some(Duration::from_mins(90)),
            time_to_full: None,
            energy_rate: 11.5,
            energy: 20.0,
            energy_full: 40.0,
            health: 0.8,
            icon_name: "battery-good-symbolic".into(),
            warning_level: WarningLevel::Low,
        }
    }

    fn state() -> PowerState {
        PowerState {
            batteries: Some(Batteries {
                on_battery: true,
                summary: Some(charge_of(42.5)),
                devices: vec![Device {
                    id: DeviceId("/bat0".into()),
                    kind: DeviceKind::Battery,
                    model: "5B10".into(),
                    charge: charge_of(42.5),
                }],
            }),
            profiles: Some(Profiles {
                active: ProfileName("balanced".into()),
                available: ["power-saver", "balanced"]
                    .map(|name| ProfileName(name.into()))
                    .to_vec(),
                performance_degraded: Some("lap-detected".into()),
            }),
            profile_lease: Some(Held {
                ends_at: Some(
                    std::time::SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_500),
                ),
            }),
        }
    }
    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Power::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn the_view_shows_what_both_daemons_reported() {
        let view = PowerView::project(&state(), &());
        assert!(view.upower_available && view.on_battery && view.profiles_available);
        let summary = view.summary.unwrap();
        assert_eq!(summary.level, 0.425);
        assert_eq!(summary.time_to_empty, Some(Duration::from_mins(90)));
        assert_eq!(summary.time_to_full, None);
        assert_eq!(view.devices.len(), 1);
        assert_eq!(view.devices[0].id, "/bat0");
        assert_eq!(view.profile, "balanced");
        assert_eq!(view.profiles, ["power-saver", "balanced"]);
        assert_eq!(view.performance_degraded.as_deref(), Some("lap-detected"));
        assert!(view.profile_leased);
        assert_eq!(view.profile_lease_end, Some(1_700_000_000.5));
    }

    #[test]
    fn the_level_and_the_health_stay_between_0_and_1() {
        let mut state = state();
        let batteries = state.batteries.as_mut().unwrap();
        batteries.summary = Some(Charge {
            health: 1.7,
            ..charge_of(140.0)
        });
        batteries.devices[0].charge = Charge {
            health: -0.2,
            ..charge_of(-5.0)
        };
        let view = PowerView::project(&state, &());
        let summary = view.summary.unwrap();
        assert_eq!((summary.level, summary.health), (1.0, 1.0));
        let charge = &view.devices[0].charge;
        assert_eq!((charge.level, charge.health), (0.0, 0.0));
    }

    #[test]
    fn a_desktop_has_upower_but_no_summary_and_a_charge_of_defaults() {
        let mut state = state();
        state.batteries.as_mut().unwrap().summary = None;
        let view = PowerView::project(&state, &());
        assert_eq!(view.summary, None);
        let definition = Power::definition();
        let written = Properties::of(&definition.globals[0], Some(&state));
        assert_eq!(written.get("upower-available"), Some(&Value::Bool(true)));
        assert_eq!(written.get("has-summary"), Some(&Value::Bool(false)));
        assert_eq!(
            written.get("summary"),
            Some(&PowerCharge::default().to_value()),
            "a struct needs every field, so the property holds the default charge"
        );
    }

    #[test]
    fn a_lease_without_an_end_has_none() {
        let mut state = state();
        state.profile_lease = Some(Held { ends_at: None });
        let view = PowerView::project(&state, &());
        assert!(view.profile_leased);
        assert_eq!(view.profile_lease_end, None);
    }

    #[test]
    fn a_missing_daemon_leaves_its_part_empty() {
        let mut state = state();
        state.profiles = None;
        state.profile_lease = None;
        let view = PowerView::project(&state, &());
        assert!(view.upower_available && !view.profiles_available);
        assert_eq!(view.profile, "");
        assert_eq!(view.profiles.len(), 0);
        assert_eq!(view.performance_degraded, None);
        assert!(!view.profile_leased);
    }

    #[test]
    fn the_actions_are_the_callbacks_the_library_declares() {
        let definition = Power::definition();
        let actions: Vec<&str> = definition.globals[0]
            .actions
            .iter()
            .map(|action| action.name)
            .collect();
        for name in ["set-profile", "lease-profile", "release-profile"] {
            assert!(actions.contains(&name), "{name} is not among {actions:?}");
        }
        assert!(
            definition.globals[0]
                .events
                .iter()
                .any(|event| event.callback == "power-battery-low")
        );
        assert!(
            definition.globals[0]
                .activities
                .iter()
                .any(|activity| activity.callback == "activity-power-battery-alert")
        );
    }
}
