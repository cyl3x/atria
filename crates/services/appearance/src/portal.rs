//! The settings portal's interface, and how its answers read.

use zbus::{OwnedVariant, Variant};

pub(crate) const NAME: &str = "org.freedesktop.portal.Desktop";
pub(crate) const NAMESPACE: &str = "org.freedesktop.appearance";
pub(crate) const COLOR_SCHEME: &str = "color-scheme";

#[zbus::proxy(
    interface = "org.freedesktop.portal.Settings",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
pub(crate) trait Settings {
    fn read_one(&self, namespace: &str, key: &str) -> zbus::Result<OwnedVariant>;

    /// Deprecated, and all a version 1 portal has: the value comes wrapped in a second variant.
    fn read(&self, namespace: &str, key: &str) -> zbus::Result<OwnedVariant>;

    #[zbus(signal)]
    fn setting_changed(&self, namespace: &str, key: &str, value: OwnedVariant) -> zbus::Result<()>;
}

/// The colour scheme number in a portal value, through the variants around it.
pub(crate) fn scheme_number(value: &Variant<'_>) -> Option<u32> {
    match value {
        Variant::U32(number) => Some(*number),
        Variant::Variant(inner) => scheme_number(inner),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_found_through_nested_variants_and_nothing_else_is_one() {
        assert_eq!(scheme_number(&Variant::U32(1)), Some(1));
        assert_eq!(
            scheme_number(&Variant::Variant(Box::new(Variant::U32(2)))),
            Some(2)
        );
        assert_eq!(scheme_number(&Variant::Str("dark".into())), None);
        assert_eq!(scheme_number(&Variant::I32(1)), None);
    }
}
