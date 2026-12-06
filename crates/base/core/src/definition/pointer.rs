//! [`PointerScrollSource`], which the library declares once for every service that takes the
//! source of a scroll.

use std::borrow::Cow;

use super::{Declarations, Shape, Value};

/// The library file that declares `PointerScrollSource`.
const LIBRARY_FILE: &str = "window.slint";

/// What a scroll gesture was made with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PointerScrollSource {
    /// A wheel notch, or a tilt of the wheel.
    #[default]
    Wheel,
    /// Fingers on a touchpad.
    Finger,
    /// A continuous scroll that isn't fingers.
    Continuous,
}

impl PointerScrollSource {
    /// The variant's name as the library declares it.
    const fn variant(self) -> &'static str {
        match self {
            Self::Wheel => "wheel",
            Self::Finger => "finger",
            Self::Continuous => "continuous",
        }
    }
}

impl Shape for PointerScrollSource {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("PointerScrollSource")
    }

    /// The library declares it: the generated file imports it.
    fn declare(declarations: &mut Declarations) {
        declarations.import("PointerScrollSource", LIBRARY_FILE);
    }

    fn to_value(&self) -> Value {
        Value::variant("PointerScrollSource", self.variant())
    }

    fn from_value(value: &Value) -> Option<Self> {
        let Value::Enum { name, variant } = value else {
            return None;
        };
        if name != "PointerScrollSource" {
            return None;
        }
        [Self::Wheel, Self::Finger, Self::Continuous]
            .into_iter()
            .find(|source| source.variant() == variant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_source_round_trips_and_the_library_declares_it() {
        for source in [
            PointerScrollSource::Wheel,
            PointerScrollSource::Finger,
            PointerScrollSource::Continuous,
        ] {
            assert_eq!(
                PointerScrollSource::from_value(&source.to_value()),
                Some(source)
            );
        }
        assert_eq!(
            PointerScrollSource::Finger.to_value(),
            Value::variant("PointerScrollSource", "finger")
        );
        assert_eq!(
            PointerScrollSource::from_value(&Value::variant("PointerScrollSource", "mouse")),
            None
        );
        let mut declarations = Declarations::default();
        PointerScrollSource::declare(&mut declarations);
        assert_eq!(
            declarations.imports(),
            [("PointerScrollSource".to_owned(), "window.slint".to_owned())]
        );
        assert_eq!(declarations.texts(), [] as [String; 0]);
    }
}
