//! The published state, the desktop's colour scheme, and what the `Appearance` global shows of it.

use atria_core::definition::{Project, Shape, View};

/// The desktop's colour scheme, as the user chose it in the system's settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "AppearanceColorScheme")]
pub enum ColorScheme {
    /// The user has no preference: a config picks its own.
    #[default]
    NoPreference,
    /// The user prefers a dark appearance.
    PreferDark,
    /// The user prefers a light appearance.
    PreferLight,
}

impl ColorScheme {
    /// The portal's `color-scheme` value: 0 no preference, 1 dark, 2 light. A value the
    /// specification doesn't define counts as no preference, as it asks.
    pub(crate) const fn from_portal(value: u32) -> Self {
        match value {
            1 => Self::PreferDark,
            2 => Self::PreferLight,
            _ => Self::NoPreference,
        }
    }
}

/// The system's appearance settings, from the freedesktop settings portal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, View)]
#[view(
    global = "Appearance",
    availability,
    available_doc = "Whether the settings portal can be asked; the properties keep their defaults while it can't."
)]
pub struct AppearanceView {
    /// The colour scheme the user chose; `no-preference` before the portal answers and where it
    /// has none.
    pub color_scheme: ColorScheme,
    /// Whether the user prefers a dark appearance (`color-scheme` is `prefer-dark`): false for
    /// `no-preference`, so a config that wants a default says what it is.
    pub dark: bool,
}

impl Project<ColorScheme> for AppearanceView {
    fn project(scheme: &ColorScheme, (): &()) -> Self {
        Self {
            color_scheme: *scheme,
            dark: *scheme == ColorScheme::PreferDark,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_portals_values_map_and_an_unknown_one_is_no_preference() {
        assert_eq!(ColorScheme::from_portal(0), ColorScheme::NoPreference);
        assert_eq!(ColorScheme::from_portal(1), ColorScheme::PreferDark);
        assert_eq!(ColorScheme::from_portal(2), ColorScheme::PreferLight);
        assert_eq!(ColorScheme::from_portal(7), ColorScheme::NoPreference);
    }

    #[test]
    fn dark_is_true_only_for_a_preference_for_dark() {
        assert!(AppearanceView::project(&ColorScheme::PreferDark, &()).dark);
        assert!(!AppearanceView::project(&ColorScheme::PreferLight, &()).dark);
        assert!(!AppearanceView::project(&ColorScheme::NoPreference, &()).dark);
    }
}
