//! The handlers a window may declare for the controllers' presses: what the service tells
//! them, in the order it happened, after the state that caused it.

use atria_core::actor::Ctx;
use atria_core::definition;

use crate::Pad;
use crate::state::{Button as Pressed, Event, Key as Shell};

/// A key for the shell's wheel, panels, and menus, such as `up` or `confirm`. May return
/// `EventResult`: `accept` takes the key.
#[derive(Debug, Clone, PartialEq, Eq, definition::Event)]
#[event(input)]
pub struct KeyPressed {
    /// The key.
    pub key: Shell,
}

/// A button went down or up, such as `l2` or `guide`.
#[derive(Debug, Clone, PartialEq, Eq, definition::Event)]
#[event(input)]
pub struct ButtonChanged {
    /// The button.
    pub button: Pressed,
    /// Whether it went down.
    pub pressed: bool,
}

/// The wheel opened or closed.
#[derive(Debug, Clone, PartialEq, Eq, definition::Event)]
#[event(input)]
pub struct WheelChanged {
    /// Whether it is open.
    pub open: bool,
}

/// Tells the handlers of `event`.
pub(crate) fn tell(event: Event, ctx: &mut Ctx<Pad>) {
    match event {
        Event::Key(key) => ctx.emit(KeyPressed { key }),
        Event::Button { button, pressed } => ctx.emit(ButtonChanged { button, pressed }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_is_someones_input() {
        use definition::Event as _;
        const { assert!(KeyPressed::INPUT && ButtonChanged::INPUT && WheelChanged::INPUT) };
    }

    #[test]
    fn every_key_has_its_own_name() {
        use definition::Shape as _;
        let keys = [
            Shell::Up,
            Shell::Down,
            Shell::Left,
            Shell::Right,
            Shell::Confirm,
            Shell::Back,
            Shell::Next,
            Shell::Previous,
        ];
        let names = [
            "up", "down", "left", "right", "confirm", "back", "next", "previous",
        ];
        for (key, name) in keys.into_iter().zip(names) {
            assert_eq!(key.to_value(), definition::Value::variant("PadKey", name));
        }
    }

    #[test]
    fn every_button_has_its_own_name() {
        use definition::Shape as _;
        let buttons = [
            Pressed::Up,
            Pressed::Down,
            Pressed::Left,
            Pressed::Right,
            Pressed::Cross,
            Pressed::Circle,
            Pressed::Triangle,
            Pressed::Square,
            Pressed::L1,
            Pressed::R1,
            Pressed::L2,
            Pressed::R2,
            Pressed::Guide,
            Pressed::Start,
            Pressed::Select,
            Pressed::L3,
            Pressed::R3,
        ];
        let names = [
            "up", "down", "left", "right", "cross", "circle", "triangle", "square", "l1", "r1",
            "l2", "r2", "guide", "start", "select", "l3", "r3",
        ];
        for (button, name) in buttons.into_iter().zip(names) {
            assert_eq!(
                button.to_value(),
                definition::Value::variant("PadButton", name)
            );
        }
    }
}
