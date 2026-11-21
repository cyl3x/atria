//! The power profiles API of power-profiles-daemon, which tlp-pd and tuned-ppd implement too: its
//! two names, reading the profiles from the mirror into plain data, and setting one. Which name
//! the run follows is the service's.

use atria_dbus::{Mirror, Props};
use zbus::names::UniqueName;
use zbus::{Connection, ObjectPath, OwnedVariant, Variant};

use crate::state::{ProfileName, Profiles};

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// Which of the API's names a daemon is reached by. The interface is named as the bus name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Api {
    /// `org.freedesktop.UPower.PowerProfiles`, since power-profiles-daemon 0.20.
    Current,
    /// `net.hadess.PowerProfiles`, the name before, which power-profiles-daemon still owns too.
    Legacy,
}

impl Api {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Current => "org.freedesktop.UPower.PowerProfiles",
            Self::Legacy => "net.hadess.PowerProfiles",
        }
    }

    const fn path(self) -> &'static str {
        match self {
            Self::Current => "/org/freedesktop/UPower/PowerProfiles",
            Self::Legacy => "/net/hadess/PowerProfiles",
        }
    }
}

impl Api {
    /// The object the daemon serves the API on.
    pub(crate) fn object(self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(self.path())
    }
}

/// The profiles `owner` serves through `api`, once the mirror has read them.
pub(crate) fn read(mirror: &Mirror, owner: &UniqueName<'_>, api: Api) -> Option<Profiles> {
    mirror.get(owner, &api.object(), api.name()).map(profiles)
}

/// Sets the active profile; the daemon checks polkit's `switch-profile` action, which the active
/// session's user has by default.
///
/// # Errors
///
/// zbus's error: the daemon's refusal, or a broken connection.
pub(crate) async fn set(
    connection: &Connection,
    owner: &UniqueName<'_>,
    api: Api,
    profile: &ProfileName,
) -> zbus::Result<()> {
    connection
        .call_method(
            Some(owner),
            api.path(),
            Some(PROPERTIES),
            "Set",
            &(
                api.name(),
                "ActiveProfile",
                Variant::from(profile.0.as_str()),
            ),
        )
        .await?;
    Ok(())
}

fn profiles(props: &Props) -> Profiles {
    let available: Vec<std::collections::HashMap<String, OwnedVariant>> =
        props.get("Profiles").unwrap_or_default();
    Profiles {
        active: ProfileName(props.get("ActiveProfile").unwrap_or_default()),
        available: available
            .into_iter()
            .filter_map(|mut profile| String::try_from(profile.remove("Profile")?).ok())
            .map(ProfileName)
            .collect(),
        performance_degraded: props
            .get::<String>("PerformanceDegraded")
            .filter(|reason| !reason.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn props<const N: usize>(entries: [(&str, Variant<'static>); N]) -> Props {
        Props::from_entries(entries)
    }

    fn profile(name: &str) -> HashMap<String, OwnedVariant> {
        HashMap::from([
            (
                "Profile".to_owned(),
                OwnedVariant::try_from(Variant::from(name.to_owned())).unwrap(),
            ),
            (
                "CpuDriver".to_owned(),
                OwnedVariant::try_from(Variant::from("amd_pstate")).unwrap(),
            ),
            (
                "PlatformDriver".to_owned(),
                OwnedVariant::try_from(Variant::from("platform_profile")).unwrap(),
            ),
        ])
    }

    #[test]
    fn the_profiles_are_read_in_the_daemons_order() {
        let read = profiles(&props([
            ("ActiveProfile", Variant::from("balanced")),
            (
                "Profiles",
                Variant::from(vec![
                    profile("power-saver"),
                    profile("balanced"),
                    profile("performance"),
                ]),
            ),
            ("PerformanceDegraded", Variant::from("")),
            ("Version", Variant::from("0.23")),
        ]));
        assert_eq!(
            read,
            Profiles {
                active: ProfileName("balanced".into()),
                available: ["power-saver", "balanced", "performance"]
                    .map(|name| ProfileName(name.into()))
                    .to_vec(),
                performance_degraded: None,
            }
        );
    }

    #[test]
    fn a_degraded_performance_profile_names_its_reason() {
        let read = profiles(&props([
            ("ActiveProfile", Variant::from("performance")),
            ("PerformanceDegraded", Variant::from("lap-detected")),
        ]));
        assert_eq!(read.performance_degraded.as_deref(), Some("lap-detected"));
        assert_eq!(read.available, []);
    }

    #[test]
    fn a_profile_entry_without_its_name_is_skipped() {
        let nameless = HashMap::from([("Driver".to_owned(), OwnedVariant::from(1_u32))]);
        let read = profiles(&props([
            ("ActiveProfile", Variant::from(7_u32)),
            (
                "Profiles",
                Variant::from(vec![nameless, profile("balanced")]),
            ),
        ]));
        assert_eq!(read.active, ProfileName(String::new()));
        assert_eq!(read.available, [ProfileName("balanced".into())]);
    }
}
