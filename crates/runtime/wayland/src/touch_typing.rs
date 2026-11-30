//! Whether the user is typing by touch: the signal an on-screen keyboard shows itself on
//! (`Keyboard.touch-typing`). A pure state machine; the Wayland events that feed it are
//! `crate::state`'s.
//!
//! It turns on when a finger lifts on a window whose focused element is a text field, and off when
//! the field loses the focus, its window loses the keyboard or goes, a key arrives from the
//! seat's keyboard, or a pointer button is pressed.

use i_slint_core::items::InputType;

/// The kind of text field that has the focus, as Slint's `InputType` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputKind {
    /// Any text.
    #[default]
    Text,
    /// A secret: the text is hidden.
    Password,
    /// Whole numbers.
    Number,
    /// Numbers with a decimal point.
    Decimal,
}

impl InputKind {
    pub(crate) fn of(input_type: InputType) -> Self {
        match input_type {
            InputType::Password => Self::Password,
            InputType::Number => Self::Number,
            InputType::Decimal => Self::Decimal,
            _ => Self::Text,
        }
    }
}

/// The window the user types into by touch, with the kind of its focused field.
#[derive(Debug)]
pub(crate) struct TouchTyping<W> {
    typing: Option<(W, InputKind)>,
}

impl<W> Default for TouchTyping<W> {
    fn default() -> Self {
        Self { typing: None }
    }
}

impl<W: PartialEq> TouchTyping<W> {
    /// The kind of field the user types into by touch; `None` while they don't.
    pub(crate) fn kind(&self) -> Option<InputKind> {
        self.typing.as_ref().map(|(_, kind)| *kind)
    }

    /// A finger lifted on `window`, after Slint handled the touch. `takes_keyboard` is false for a
    /// window whose keyboard interactivity is `none` (an on-screen keyboard's own), whose taps
    /// change nothing; `field` is the kind of the text field that has the window's focus, if any.
    pub(crate) fn touch_ended(
        &mut self,
        window: W,
        takes_keyboard: bool,
        field: Option<InputKind>,
    ) {
        if !takes_keyboard {
            return;
        }
        if let Some(kind) = field {
            self.typing = Some((window, kind));
        }
    }

    /// The focus of `window`'s text fields changed: `field` is the kind of the one that has it
    /// now, if any.
    pub(crate) fn focus_changed(&mut self, window: &W, field: Option<InputKind>) {
        let Some((typing, kind)) = &mut self.typing else {
            return;
        };
        if typing != window {
            return;
        }
        match field {
            Some(now) => *kind = now,
            None => self.typing = None,
        }
    }

    /// `window` lost the keyboard, or hid, or is gone.
    pub(crate) fn window_left(&mut self, window: &W) {
        if self
            .typing
            .as_ref()
            .is_some_and(|(typing, _)| typing == window)
        {
            self.typing = None;
        }
    }

    /// A key came from the seat's keyboard.
    pub(crate) fn key(&mut self) {
        self.typing = None;
    }

    /// A pointer button was pressed.
    pub(crate) fn button(&mut self) {
        self.typing = None;
    }

    /// The shell asked to end it (an on-screen keyboard's hide key). The next touch that would
    /// turn it on does.
    pub(crate) fn dismiss(&mut self) {
        self.typing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::InputKind::{Number, Password, Text};
    use super::*;

    fn typing_in(window: &'static str, field: InputKind) -> TouchTyping<&'static str> {
        let mut state = TouchTyping::default();
        state.touch_ended(window, true, Some(field));
        state
    }

    #[test]
    fn a_tap_that_ends_on_a_window_with_a_focused_field_turns_it_on() {
        let mut state = TouchTyping::default();
        assert_eq!(state.kind(), None);
        state.touch_ended("launcher", true, Some(Password));
        assert_eq!(state.kind(), Some(Password));
    }

    #[test]
    fn a_tap_on_a_window_whose_field_already_had_the_focus_counts_the_same() {
        // the platform reads the focus after the touch, so a field focused before the tap (the
        // lock screen's) is the same input as one the tap focused
        let mut state = TouchTyping::default();
        state.touch_ended("lock", true, Some(Text));
        assert_eq!(state.kind(), Some(Text));
    }

    #[test]
    fn a_tap_on_a_window_without_a_focused_field_turns_nothing_on() {
        let mut state = TouchTyping::default();
        state.touch_ended("bar", true, None);
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn a_tap_on_a_window_that_takes_no_keyboard_changes_nothing() {
        let mut state = typing_in("launcher", Text);
        state.touch_ended("keyboard", false, None);
        assert_eq!(state.kind(), Some(Text));
        state.touch_ended("keyboard", false, Some(Number));
        assert_eq!(state.kind(), Some(Text));

        let mut state = TouchTyping::default();
        state.touch_ended("keyboard", false, Some(Text));
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn the_field_losing_the_focus_turns_it_off() {
        let mut state = typing_in("launcher", Text);
        state.focus_changed(&"other", None);
        assert_eq!(state.kind(), Some(Text), "another window's field");
        state.focus_changed(&"launcher", None);
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn focus_moving_to_another_field_keeps_it_on_with_the_new_kind() {
        let mut state = typing_in("panel", Text);
        state.focus_changed(&"panel", Some(Number));
        assert_eq!(state.kind(), Some(Number));
    }

    #[test]
    fn a_field_gaining_the_focus_alone_does_not_turn_it_on() {
        let mut state = TouchTyping::default();
        state.focus_changed(&"panel", Some(Text));
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn its_window_losing_the_keyboard_or_going_turns_it_off() {
        let mut state = typing_in("launcher", Text);
        state.window_left(&"bar");
        assert_eq!(state.kind(), Some(Text));
        state.window_left(&"launcher");
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn a_key_from_the_keyboard_turns_it_off() {
        let mut state = typing_in("launcher", Text);
        state.key();
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn a_pointer_button_turns_it_off() {
        let mut state = typing_in("launcher", Text);
        state.button();
        assert_eq!(state.kind(), None);
    }

    #[test]
    fn dismissing_turns_it_off_and_the_next_tap_on_a_focused_field_turns_it_on() {
        let mut state = typing_in("launcher", Text);
        state.dismiss();
        assert_eq!(state.kind(), None);
        state.touch_ended("keyboard", false, None);
        assert_eq!(state.kind(), None);
        state.touch_ended("launcher", true, Some(Text));
        assert_eq!(state.kind(), Some(Text));
    }

    #[test]
    fn a_tap_in_another_window_moves_it() {
        let mut state = typing_in("a", Text);
        state.touch_ended("b", true, Some(Password));
        assert_eq!(state.kind(), Some(Password));
        state.window_left(&"a");
        assert_eq!(state.kind(), Some(Password));
    }
}
