//! The `InputMethod` global: the text field of another client that wants input, and writing text
//! into it.

use atria_core::UnavailableReason;
use atria_core::definition::{Action, Activity, Project, View};

use crate::ProtocolsState;
use crate::state::{InputMethodStatus, InputPurpose, Text};

/// The text field of another client that has the keyboard and wants text, on a compositor with
/// `zwp_input_method_v2` and `zwp_virtual_keyboard_v1`, from the protocols service.
///
/// It exists for an on-screen keyboard that types into other applications, and only where the
/// user allowed that when starting the shell (`ATRIA_INPUT_METHOD`, `touch` or `always`; the
/// default is off, and `availability` says `not-configured`). Only clients that enable text input
/// are seen. The shell's own windows are typed into with `Keyboard`, not through this. Another
/// input method on the seat (fcitx5) makes `availability` `in-use`, and a compositor without
/// `zwp_input_method_v2` `not-supported`.
///
/// `press` and `release` send keys that aren't text through a virtual keyboard that has the
/// seat's own keymap, to whatever client has the keyboard, whether or not it has a text field
/// `active`: they need the same grant and an `InputMethodKeyboard`, and do nothing without them.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "InputMethod",
    availability,
    available_doc = "Whether the input method works: the service reaches the compositor, the shell was started allowing it, the compositor has `zwp_input_method_v2` and no other input method holds the seat. `availability` says which of them is missing: `starting` until the compositor answered or while nothing places an `InputMethodKeyboard`, `not-configured`, `not-supported` or `in-use`."
)]
pub struct InputMethodView {
    /// Whether the shell waits for a touch device before it takes the input method: it was
    /// started with `ATRIA_INPUT_METHOD=touch` and the seat has none.
    #[view(activity = InputMethodKeyboard)]
    pub waiting_for_touch: bool,
    /// Whether a text field of another client has the keyboard and wants input.
    #[view(activity = InputMethodKeyboard)]
    pub active: bool,
    /// What the field wants to be filled with.
    #[view(activity = InputMethodKeyboard)]
    pub purpose: InputPurpose,
    /// The text around the cursor. Empty for a password, a PIN and a field that hides its text.
    #[view(activity = InputMethodKeyboard)]
    pub surrounding_text: Text,
    /// The cursor's offset in `surrounding-text`, in bytes.
    #[view(activity = InputMethodKeyboard)]
    pub cursor: i32,
}

impl Project<ProtocolsState> for InputMethodView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        let method = &state.input_method;
        Self {
            waiting_for_touch: method.status == InputMethodStatus::NoTouch,
            active: method.active,
            purpose: method.purpose,
            surrounding_text: method.surrounding.clone(),
            cursor: i32::try_from(method.cursor).unwrap_or(0),
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        match state.input_method.status {
            InputMethodStatus::Ready | InputMethodStatus::NoTouch => None,
            InputMethodStatus::Starting => Some(UnavailableReason::Starting),
            InputMethodStatus::Off => Some(UnavailableReason::NotConfigured),
            InputMethodStatus::Unsupported => Some(UnavailableReason::NotSupported),
            InputMethodStatus::Taken => Some(UnavailableReason::InUse),
        }
    }
}

/// Watches the text fields of other clients: place it in the keyboard's window, which must be a
/// `Logic`, since the keyboard has to learn that a field went active before it shows. It takes
/// the seat's one input-method slot while it exists, so the compositor refuses an input method
/// that starts later (fcitx5). Nothing is bound while none is placed.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct InputMethodKeyboard;

/// Puts `text` into the field. Does nothing while no field is `active`, and for a text with a
/// NUL. A long text goes in parts.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Commit {
    /// The text.
    pub text: Text,
}

/// Deletes `before` bytes before the cursor and `after` bytes after it.
///
/// It does nothing while no field is `active`, and for a count that is negative or a million or
/// more.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Delete {
    /// How many bytes before the cursor.
    pub before: i32,
    /// How many bytes after it.
    pub after: i32,
}

/// Presses `key` on the seat's keyboard and holds it until `release`.
///
/// It goes to the client that has the keyboard, for what isn't text: Backspace where a field sent
/// no text, arrows, Return, Tab, Escape, Ctrl combinations, and text for a client that never
/// enables text input. `key` is a `Key` value (`Key.Backspace`, `Key.LeftArrow`) or one character,
/// typed with the Shift or `AltGr` its place in the layout needs. A modifier (`Key.Control`,
/// `Key.Shift`, `Key.Alt`, `Key.AltGr`, `Key.Meta`) is held until its `release`, and counts for
/// the keys pressed meanwhile. A key the layout can't type is ignored. Only while `available`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Press {
    /// The key, as `Keyboard` takes it.
    pub key: Text,
}

/// Releases `key`, which `press` held. Does nothing for a key that isn't held.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Release {
    /// The key, as it was given to `press`.
    pub key: Text,
}

/// A count of bytes a config gave: not negative, and not absurd.
pub(crate) fn count(bytes: i32) -> Option<u32> {
    u32::try_from(bytes).ok().filter(|bytes| *bytes < 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_is_a_number_of_bytes_that_is_not_negative_or_absurd() {
        assert_eq!(count(3), Some(3));
        for bad in [-1, i32::MIN, 1_000_000, i32::MAX] {
            assert_eq!(count(bad), None);
        }
    }
}
