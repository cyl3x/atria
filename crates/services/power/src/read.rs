//! The published state as a function of what the mirror holds: no read, no bus, so a test fills a
//! mirror and checks the result.

use atria_dbus::Mirror;
use atria_lease::Lease;
use zbus::ObjectPath;
use zbus::names::OwnedUniqueName;

use crate::profiles::{self, Api};
use crate::state::{Batteries, Device, PowerState, ProfileName};
use crate::upower::{self, DEVICE, Path, UPOWER, UPOWER_PATH};

/// UPower as the run follows it: its owner and what its method calls named.
#[derive(Debug)]
pub(crate) struct UPowerLink {
    pub(crate) owner: OwnedUniqueName,
    /// The display device, once UPower has named it.
    pub(crate) display: Option<Path>,
    /// Whether UPower has listed its devices.
    pub(crate) listed: bool,
}

impl UPowerLink {
    pub(crate) fn new(owner: OwnedUniqueName) -> Self {
        Self {
            owner,
            display: None,
            listed: false,
        }
    }
}

/// The power profiles daemon as the run follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProfilesLink {
    pub(crate) owner: OwnedUniqueName,
    pub(crate) api: Api,
}

/// The daemons a run follows.
#[derive(Debug, Default)]
pub(crate) struct Followed {
    pub(crate) upower: Option<UPowerLink>,
    pub(crate) profiles: Option<ProfilesLink>,
}

/// The state: each daemon's part once the mirror has read what it needs, `None` before.
pub(crate) fn state(
    mirror: &Mirror,
    followed: &Followed,
    lease: Option<&Lease<ProfileName>>,
) -> PowerState {
    PowerState {
        batteries: followed
            .upower
            .as_ref()
            .and_then(|link| batteries(mirror, link)),
        profiles: followed
            .profiles
            .as_ref()
            .and_then(|link| profiles::read(mirror, link.owner.inner(), link.api)),
        profile_lease: lease.map(Lease::held),
    }
}

/// UPower's part: the manager, the display device and the list of devices have been read. A
/// device that hasn't been read is left out until it has.
fn batteries(mirror: &Mirror, link: &UPowerLink) -> Option<Batteries> {
    if !link.listed {
        return None;
    }
    let owner = link.owner.inner();
    let manager = mirror.get(
        owner,
        &ObjectPath::from_static_str_unchecked(UPOWER_PATH),
        UPOWER,
    )?;
    let display = link.display.as_ref()?;
    let summary = upower::summary(mirror.get(owner, display, DEVICE)?);
    let mut devices: Vec<Device> = mirror
        .objects(owner, DEVICE)
        .filter(|(path, _props)| *path != display)
        .filter_map(|(path, props)| upower::device(path, props))
        .collect();
    devices.sort_by(|a, b| {
        let rank = |device: &Device| (!device.kind.powers_the_computer(), device.id.clone());
        rank(a).cmp(&rank(b))
    });
    Some(Batteries {
        on_battery: upower::on_battery(manager),
        summary,
        devices,
    })
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use atria_lease::Lease;
    use zbus::Variant;
    use zbus::names::UniqueName;

    use super::*;
    use crate::state::{ChargeState, DeviceId, DeviceKind, Profiles};

    const UPOWER_OWNER: &str = ":1.10";
    const PROFILES_OWNER: &str = ":1.11";
    const DISPLAY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
    const BAT0: &str = "/org/freedesktop/UPower/devices/battery_BAT0";
    const MOUSE: &str = "/org/freedesktop/UPower/devices/mouse_0";
    const AC: &str = "/org/freedesktop/UPower/devices/line_power_AC";

    fn unique(name: &str) -> OwnedUniqueName {
        OwnedUniqueName::try_from(name).unwrap()
    }

    fn path(path: &'static str) -> Path {
        ObjectPath::from_static_str(path).unwrap()
    }

    fn device(kind: u32, percentage: f64) -> [(&'static str, Variant<'static>); 4] {
        [
            ("Type", Variant::from(kind)),
            ("IsPresent", Variant::from(true)),
            ("Percentage", Variant::from(percentage)),
            ("State", Variant::from(2_u32)),
        ]
    }

    fn link() -> UPowerLink {
        UPowerLink {
            owner: unique(UPOWER_OWNER),
            display: Some(path(DISPLAY)),
            listed: true,
        }
    }

    /// UPower with a battery, a mouse and line power, all read.
    fn filled() -> Mirror {
        let mut mirror = Mirror::detached();
        let owner = UniqueName::try_from(UPOWER_OWNER).unwrap();
        mirror.fill(
            &owner,
            &path(UPOWER_PATH),
            UPOWER,
            [("OnBattery", Variant::from(true))],
        );
        for (object, kind, percentage) in [
            (DISPLAY, 2, 42.0),
            (BAT0, 2, 42.0),
            (MOUSE, 5, 70.0),
            (AC, 1, 0.0),
        ] {
            mirror.fill(&owner, &path(object), DEVICE, device(kind, percentage));
        }
        mirror
    }

    #[test]
    fn the_batteries_are_the_manager_the_display_device_and_every_device_read() {
        let followed = Followed {
            upower: Some(link()),
            profiles: None,
        };
        let state = state(&filled(), &followed, None);
        let batteries = state.batteries.unwrap();
        assert!(batteries.on_battery);
        let summary = batteries.summary.unwrap();
        assert_eq!(summary.percentage, 42.0);
        assert_eq!(summary.state, ChargeState::Discharging);
        let devices: Vec<_> = batteries
            .devices
            .iter()
            .map(|device| (device.id.clone(), device.kind))
            .collect();
        // the computer's batteries first, line power and the display device left out
        assert_eq!(
            devices,
            [
                (DeviceId(BAT0.into()), DeviceKind::Battery),
                (DeviceId(MOUSE.into()), DeviceKind::Mouse),
            ]
        );
        assert_eq!(state.profiles, None);
    }

    #[test]
    fn upower_shows_only_once_the_list_the_display_device_and_the_manager_are_in() {
        let mirror = filled();
        let mut unlisted = link();
        unlisted.listed = false;
        let mut nameless = link();
        nameless.display = None;
        for link in [unlisted, nameless] {
            let followed = Followed {
                upower: Some(link),
                profiles: None,
            };
            assert_eq!(state(&mirror, &followed, None).batteries, None);
        }
        let followed = Followed {
            upower: Some(link()),
            profiles: None,
        };
        assert_eq!(
            state(&Mirror::detached(), &followed, None).batteries,
            None,
            "nothing read yet"
        );
    }

    #[test]
    fn a_device_not_read_yet_is_left_out() {
        let mut mirror = Mirror::detached();
        let owner = UniqueName::try_from(UPOWER_OWNER).unwrap();
        mirror.fill(&owner, &path(UPOWER_PATH), UPOWER, []);
        mirror.fill(&owner, &path(DISPLAY), DEVICE, device(2, 42.0));
        let followed = Followed {
            upower: Some(link()),
            profiles: None,
        };
        let batteries = state(&mirror, &followed, None).batteries.unwrap();
        assert!(!batteries.on_battery);
        assert_eq!(batteries.devices.len(), 0);
    }

    #[test]
    fn the_profiles_come_from_the_daemon_that_is_followed() {
        let mut mirror = Mirror::detached();
        let owner = UniqueName::try_from(PROFILES_OWNER).unwrap();
        mirror.fill(
            &owner,
            &Api::Current.object(),
            Api::Current.name(),
            [("ActiveProfile", Variant::from("balanced"))],
        );
        let followed = Followed {
            upower: None,
            profiles: Some(ProfilesLink {
                owner: unique(PROFILES_OWNER),
                api: Api::Current,
            }),
        };
        let lease = Lease::take(
            None,
            &ProfileName("balanced".into()),
            ProfileName("performance".into()),
            None::<SystemTime>,
        );
        let state = state(&mirror, &followed, Some(&lease));
        assert_eq!(
            state.profiles,
            Some(Profiles {
                active: ProfileName("balanced".into()),
                available: vec![],
                performance_degraded: None,
            })
        );
        assert_eq!(state.profile_lease, Some(lease.held()));
        // the other name's object isn't read
        let legacy = Followed {
            upower: None,
            profiles: Some(ProfilesLink {
                owner: unique(PROFILES_OWNER),
                api: Api::Legacy,
            }),
        };
        assert_eq!(self::state(&mirror, &legacy, None).profiles, None);
    }
}
