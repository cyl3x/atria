//! The runtime side of `Keyboard.send`, `press` and `release`, which have the Wayland platform
//! press and release a key in the shell's own windows. A controller's key that no config handler
//! claims takes the same way ([`pad_key`]).

use atria_wayland::{Handle, KeyAction, KeyModifiers};
use slint::{ComponentHandle, SharedString, platform::Key};
use slint_interpreter::{ComponentInstance, Value};

/// Implements `Keyboard.send`, `press` and `release` in `instance`. The key goes to the shell
/// window that has the keyboard, else to `instance`'s window.
pub(crate) fn connect(instance: &ComponentInstance, platform: &Handle) {
    for (callback, action) in [
        ("send", KeyAction::Tap),
        ("press", KeyAction::Press),
        ("release", KeyAction::Release),
    ] {
        let platform = platform.clone();
        let window = instance.as_weak();
        let result = instance.set_global_callback("Keyboard", callback, move |args| {
            let (Some(Value::String(text)), Some(modifiers)) = (args.first(), args.get(1)) else {
                return Value::Void;
            };
            let Some(window) = window.upgrade() else {
                return Value::Void;
            };
            if let Err(error) = platform.send_key(
                Some(window.window()),
                text.clone(),
                modifiers_of(modifiers),
                action,
            ) {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    callback,
                    "sending a key from a config"
                );
            }
            Value::Void
        });
        if let Err(error) = result {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                callback,
                "implementing a Keyboard callback"
            );
        }
    }
}

/// The modifiers of a `KeyboardModifiers` value: one that isn't a struct holds none.
fn modifiers_of(value: &Value) -> KeyModifiers {
    let held = |field: &str| match value {
        Value::Struct(modifiers) => modifiers.get_field(field) == Some(&Value::Bool(true)),
        _ => false,
    };
    KeyModifiers {
        shift: held("shift"),
        control: held("control"),
        alt: held("alt"),
        meta: held("meta"),
    }
}

/// The key a controller's `pad-key-pressed` stands for: arrows for the D-pad, Return for confirm,
/// Escape for back, and Tab and Shift+Tab for the shoulder buttons, which move the focus.
pub(crate) fn pad_key(name: &str) -> Option<SharedString> {
    Some(
        match name {
            "up" => Key::UpArrow,
            "down" => Key::DownArrow,
            "left" => Key::LeftArrow,
            "right" => Key::RightArrow,
            "confirm" => Key::Return,
            "back" => Key::Escape,
            "next" => Key::Tab,
            "previous" => Key::Backtab,
            _ => return None,
        }
        .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pad_key_has_a_key() {
        for name in [
            "up", "down", "left", "right", "confirm", "back", "next", "previous",
        ] {
            assert!(pad_key(name).is_some(), "{name}");
        }
        assert_eq!(pad_key("guide"), None);
    }

    #[test]
    fn modifiers_are_read_by_field() {
        let value = Value::Struct(
            [
                ("shift".to_owned(), Value::Bool(true)),
                ("alt".to_owned(), Value::Bool(false)),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            modifiers_of(&value),
            KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            }
        );
        assert_eq!(modifiers_of(&Value::Void), KeyModifiers::default());
    }
}
