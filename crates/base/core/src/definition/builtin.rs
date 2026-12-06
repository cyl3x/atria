//! The types Slint builds in, which a service's actions and views use by their Slint names:
//! `color`, `PointerEventKind`, `PointerEventButton`, `KeyboardModifiers` and `MouseCursor`.
//! None is declared or imported by a generated file.

use std::borrow::Cow;

use super::{Shape, Value};

/// A Slint `color`: 8 bits per channel, not premultiplied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Color {
    /// The red channel.
    pub red: u8,
    /// The green channel.
    pub green: u8,
    /// The blue channel.
    pub blue: u8,
    /// The opacity; 0 is transparent.
    pub alpha: u8,
}

impl Shape for Color {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("color")
    }

    fn to_value(&self) -> Value {
        Value::Color(*self)
    }

    fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Color(color) => Some(*color),
            _ => None,
        }
    }
}

/// Slint's `KeyboardModifiers`: the modifier keys held at an event.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors Slint's struct, one flag per key"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KeyboardModifiers {
    /// The Alt key.
    pub alt: bool,
    /// The Control key.
    pub control: bool,
    /// The Shift key.
    pub shift: bool,
    /// The Meta (Super) key.
    pub meta: bool,
}

impl Shape for KeyboardModifiers {
    const IS_STRUCT: bool = true;

    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("KeyboardModifiers")
    }

    /// The fields in the order a value read from a config has them: by name.
    fn to_value(&self) -> Value {
        Value::record([
            ("alt", Value::Bool(self.alt)),
            ("control", Value::Bool(self.control)),
            ("meta", Value::Bool(self.meta)),
            ("shift", Value::Bool(self.shift)),
        ])
    }

    fn from_value(value: &Value) -> Option<Self> {
        let key = |name| value.field(name)?.as_bool();
        Some(Self {
            alt: key("alt")?,
            control: key("control")?,
            shift: key("shift")?,
            meta: key("meta")?,
        })
    }

    fn slint_field(field: &str) -> Option<&'static str> {
        ["alt", "control", "shift", "meta"]
            .into_iter()
            .find(|name| *name == field)
    }
}

/// An enum Slint builds in, written by the variants' Slint names.
macro_rules! builtin_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident = $slint:literal,)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)*
        }

        impl $name {
            /// The variant's name as Slint writes it.
            const fn variant(self) -> &'static str {
                match self {
                    $(Self::$variant => $slint,)*
                }
            }
        }

        impl Shape for $name {
            fn slint_type() -> Cow<'static, str> {
                Cow::Borrowed(stringify!($name))
            }

            fn to_value(&self) -> Value {
                Value::variant(stringify!($name), self.variant())
            }

            fn from_value(value: &Value) -> Option<Self> {
                let Value::Enum { name, variant } = value else {
                    return None;
                };
                if name != stringify!($name) {
                    return None;
                }
                [$(Self::$variant,)*]
                    .into_iter()
                    .find(|candidate| candidate.variant() == variant)
            }
        }
    };
}

builtin_enum! {
    /// What happened to the button of a pointer event.
    PointerEventKind {
        /// The event was cancelled.
        #[default]
        Cancel = "cancel",
        /// The button went down.
        Down = "down",
        /// The button went up.
        Up = "up",
        /// The pointer moved.
        Move = "move",
    }
}

builtin_enum! {
    /// The button of a pointer event.
    PointerEventButton {
        /// None of the others, or no button.
        #[default]
        Other = "other",
        /// The left button.
        Left = "left",
        /// The right button.
        Right = "right",
        /// The middle button.
        Middle = "middle",
        /// The back button.
        Back = "back",
        /// The forward button.
        Forward = "forward",
    }
}

builtin_enum! {
    /// The pointer's cursor over a window: the shapes a compositor draws.
    MouseCursor {
        /// The default arrow.
        #[default]
        Default = "default",
        /// No cursor.
        None = "none",
        /// Help is available.
        Help = "help",
        /// A link: a pointing hand.
        Pointer = "pointer",
        /// Busy, yet it can be used.
        Progress = "progress",
        /// Busy.
        Wait = "wait",
        /// A crosshair.
        Crosshair = "crosshair",
        /// Text can be selected.
        Text = "text",
        /// An alias is made.
        Alias = "alias",
        /// A copy is made.
        Copy = "copy",
        /// Something is moved.
        Move = "move",
        /// Something can't be dropped here.
        NoDrop = "no-drop",
        /// The action isn't allowed.
        NotAllowed = "not-allowed",
        /// Something can be grabbed.
        Grab = "grab",
        /// Something is grabbed.
        Grabbing = "grabbing",
        /// A column resizes horizontally.
        ColResize = "col-resize",
        /// A row resizes vertically.
        RowResize = "row-resize",
        /// An edge resizes up.
        NResize = "n-resize",
        /// An edge resizes right.
        EResize = "e-resize",
        /// An edge resizes down.
        SResize = "s-resize",
        /// An edge resizes left.
        WResize = "w-resize",
        /// A corner resizes up and right.
        NeResize = "ne-resize",
        /// A corner resizes up and left.
        NwResize = "nw-resize",
        /// A corner resizes down and right.
        SeResize = "se-resize",
        /// A corner resizes down and left.
        SwResize = "sw-resize",
        /// An edge resizes left and right.
        EwResize = "ew-resize",
        /// An edge resizes up and down.
        NsResize = "ns-resize",
        /// A corner resizes along the diagonal from up and right.
        NeswResize = "nesw-resize",
        /// A corner resizes along the diagonal from up and left.
        NwseResize = "nwse-resize",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_type_round_trips_and_refuses_the_others() {
        let color = Color {
            red: 255,
            green: 51,
            blue: 51,
            alpha: 128,
        };
        assert_eq!(Color::from_value(&color.to_value()), Some(color));
        assert_eq!(Color::from_value(&Value::Number(1.0)), None);
        let keys = KeyboardModifiers {
            alt: true,
            meta: true,
            ..KeyboardModifiers::default()
        };
        assert_eq!(KeyboardModifiers::from_value(&keys.to_value()), Some(keys));
        let missing = Value::record([("alt", Value::Bool(true))]);
        assert_eq!(KeyboardModifiers::from_value(&missing), None);
        let button = PointerEventButton::Forward;
        assert_eq!(
            PointerEventButton::from_value(&button.to_value()),
            Some(button)
        );
        assert_eq!(
            PointerEventButton::from_value(&PointerEventKind::Down.to_value()),
            None,
            "another enum"
        );
        assert_eq!(
            PointerEventKind::from_value(&Value::variant("PointerEventKind", "drag")),
            None
        );
    }

    #[test]
    fn every_variant_round_trips_under_its_slint_name() {
        for cursor in [
            MouseCursor::Default,
            MouseCursor::None,
            MouseCursor::NoDrop,
            MouseCursor::NeswResize,
            MouseCursor::NwseResize,
        ] {
            assert_eq!(MouseCursor::from_value(&cursor.to_value()), Some(cursor));
        }
        assert_eq!(
            MouseCursor::NotAllowed.to_value(),
            Value::variant("MouseCursor", "not-allowed")
        );
        assert_eq!(MouseCursor::default(), MouseCursor::Default);
    }

    #[test]
    fn the_slint_names_are_the_builtin_types() {
        assert_eq!(Color::slint_type(), "color");
        assert_eq!(KeyboardModifiers::slint_type(), "KeyboardModifiers");
        assert_eq!(PointerEventKind::slint_type(), "PointerEventKind");
        assert_eq!(PointerEventButton::slint_type(), "PointerEventButton");
        assert_eq!(MouseCursor::slint_type(), "MouseCursor");
        assert_eq!(KeyboardModifiers::slint_field("shift"), Some("shift"));
        assert_eq!(KeyboardModifiers::slint_field("hyper"), None);
    }
}
