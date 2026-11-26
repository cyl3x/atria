//! The input method: the text field of another client that has the keyboard, and committing text
//! into it. One `zwp_input_method_v2` per seat, bound while a window wants it, the policy allows
//! it, and (for the touch policy) the seat has a touch device.
//!
//! # Notes
//!
//! - **Passive.** The shell never grabs the keyboard through the input method, so keys keep going
//!   to the client as before; the object only learns of the focused field and writes text.
//! - **Only clients that enable text input are seen.** The compositor relays `zwp_text_input_v3`:
//!   a client that never enables it (Xwayland, most terminals) is never active, and the shell's own
//!   windows don't enable it either, so they are typed into with `Keyboard`.
//! - **State is applied at `done`.** `activate`, `deactivate`, `surrounding_text` and
//!   `content_type` are double buffered; `commit` carries the number of `done` events seen.
//! - **Secrets stay out.** A password or PIN purpose, and a hint of hidden or sensitive text, give
//!   no surrounding text.
//! - **One input method per seat.** The compositor tells a second one `unavailable`; it stays
//!   unavailable until the next connection.

use tracing::{debug, warn};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose,
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};

use super::{Client, Demand};
use crate::state::{InputMethodState, InputMethodStatus, InputPurpose, Text};
use crate::{Command, InputMethodPolicy};

/// What the compositor said since the last `done`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Pending {
    active: bool,
    purpose: InputPurpose,
    secret_hint: bool,
    surrounding: Text,
    cursor: u32,
}

impl Pending {
    /// What a window sees once the compositor says `done`.
    fn shown(&self) -> InputMethodState {
        let secret =
            matches!(self.purpose, InputPurpose::Password | InputPurpose::Pin) || self.secret_hint;
        let keep = self.active && !secret;
        InputMethodState {
            status: InputMethodStatus::Ready,
            active: self.active,
            purpose: if self.active {
                self.purpose
            } else {
                InputPurpose::Normal
            },
            surrounding: if keep {
                self.surrounding.clone()
            } else {
                Text::default()
            },
            cursor: if keep { self.cursor } else { 0 },
        }
    }
}

/// What is bound for the input method.
#[derive(Debug)]
pub(super) struct LiveInputMethod {
    binding: Binding,
    pending: Pending,
    shown: InputMethodState,
    /// The number of `done` events seen: what a `commit` is made with.
    serial: u32,
}

/// What came of asking for the input method.
#[derive(Debug)]
enum Binding {
    /// The seat's input method is ours.
    Bound(ZwpInputMethodV2),
    /// The compositor has no input method to give.
    Unsupported,
    /// Another input method holds the seat.
    Taken,
}

impl LiveInputMethod {
    /// Lets go of the input method, if it is ours.
    fn release(self) {
        if let Binding::Bound(method) = self.binding {
            method.destroy();
        }
    }

    /// Whether the input method is bound and not refused: what keys are granted with.
    pub(super) fn is_available(&self) -> bool {
        matches!(self.binding, Binding::Bound(_))
    }
}

/// Whether the input method should be bound now.
fn allowed(policy: InputMethodPolicy, touch: bool) -> bool {
    match policy {
        InputMethodPolicy::Off => false,
        InputMethodPolicy::Touch => touch,
        InputMethodPolicy::Always => true,
    }
}

impl Client {
    pub(super) fn watch_input_method(&mut self, demand: &Demand) {
        self.input_method_wanted = demand
            .wants_input_method()
            .then_some(demand.input_method_policy);
        self.sync_input_method();
    }

    /// The seat got or lost a touch device.
    pub(super) fn touch_changed(&mut self) {
        self.sync_input_method();
    }

    fn sync_input_method(&mut self) {
        let Some(policy) = self.input_method_wanted else {
            self.stop_keys();
            if let Some(live) = self.input_method.take() {
                live.release();
                self.updates.input_method = Some(InputMethodState::default());
            }
            return;
        };
        if !allowed(policy, self.touch) {
            self.stop_keys();
            if let Some(live) = self.input_method.take() {
                live.release();
            }
            self.updates.input_method = Some(InputMethodState {
                status: InputMethodStatus::NoTouch,
                ..InputMethodState::default()
            });
            return;
        }
        if self.input_method.is_none() {
            let manager = self
                .globals
                .bind::<ZwpInputMethodManagerV2, _, _>(&self.qh, 1..=1, ())
                .ok();
            let method = manager
                .zip(self.seat.as_ref())
                .map(|(manager, seat)| manager.get_input_method(seat, &self.qh, ()));
            self.input_method = Some(LiveInputMethod {
                binding: method.map_or(Binding::Unsupported, Binding::Bound),
                pending: Pending::default(),
                shown: InputMethodState {
                    status: InputMethodStatus::Ready,
                    ..InputMethodState::default()
                },
                serial: 0,
            });
        }
        self.publish_input_method();
    }

    fn publish_input_method(&mut self) {
        let Some(live) = &mut self.input_method else {
            return;
        };
        let state = match live.binding {
            Binding::Unsupported => InputMethodState {
                status: InputMethodStatus::Unsupported,
                ..InputMethodState::default()
            },
            Binding::Taken => InputMethodState {
                status: InputMethodStatus::Taken,
                ..InputMethodState::default()
            },
            Binding::Bound(_) => live.shown.clone(),
        };
        self.updates.input_method = Some(state);
    }

    pub(super) fn input_method_command(&mut self, command: &Command) {
        let Some(live) = &self.input_method else {
            return;
        };
        let (Binding::Bound(method), true) = (&live.binding, live.shown.active) else {
            debug!("no field wants text: nothing was written");
            return;
        };
        match command {
            Command::CommitText(text) => {
                // a NUL can't be marshalled, and a request over the protocol's message size makes
                // the compositor drop the connection
                if text.0.contains('\0') {
                    debug!("a text with a NUL was not committed");
                    return;
                }
                for part in split(&text.0, COMMIT_LIMIT) {
                    method.commit_string(part.to_owned());
                    method.commit(live.serial);
                }
            }
            Command::DeleteSurrounding { before, after } => {
                method.delete_surrounding_text(*before, *after);
                method.commit(live.serial);
            }
            _ => {}
        }
    }
}

/// The most bytes one `commit_string` carries: the protocol's messages are at most 4096 bytes
/// with their header.
const COMMIT_LIMIT: usize = 4000;

/// `text` in parts of at most `limit` bytes, cut at character boundaries.
fn split(text: &str, limit: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = limit.min(rest.len());
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (part, tail) = rest.split_at(end);
        rest = tail;
        Some(part)
    })
}

fn purpose_of(purpose: ContentPurpose) -> InputPurpose {
    match purpose {
        ContentPurpose::Alpha => InputPurpose::Alpha,
        ContentPurpose::Digits => InputPurpose::Digits,
        ContentPurpose::Number => InputPurpose::Number,
        ContentPurpose::Phone => InputPurpose::Phone,
        ContentPurpose::Url => InputPurpose::Url,
        ContentPurpose::Email => InputPurpose::Email,
        ContentPurpose::Name => InputPurpose::Name,
        ContentPurpose::Password => InputPurpose::Password,
        ContentPurpose::Pin => InputPurpose::Pin,
        ContentPurpose::Date => InputPurpose::Date,
        ContentPurpose::Time => InputPurpose::Time,
        ContentPurpose::Datetime => InputPurpose::Datetime,
        ContentPurpose::Terminal => InputPurpose::Terminal,
        _ => InputPurpose::Normal,
    }
}

wayland_client::delegate_noop!(Client: ignore ZwpInputMethodManagerV2);

impl Dispatch<ZwpInputMethodV2, ()> for Client {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.input_method.count();
        let Some(live) = &mut state.input_method else {
            return;
        };
        let unavailable = matches!(event, zwp_input_method_v2::Event::Unavailable);
        match event {
            zwp_input_method_v2::Event::Activate => {
                live.pending = Pending {
                    active: true,
                    ..Pending::default()
                };
            }
            zwp_input_method_v2::Event::Deactivate => live.pending.active = false,
            zwp_input_method_v2::Event::SurroundingText { text, cursor, .. } => {
                live.pending.surrounding = Text(text.into());
                live.pending.cursor = cursor;
            }
            zwp_input_method_v2::Event::ContentType { hint, purpose } => {
                live.pending.purpose = purpose
                    .into_result()
                    .map_or(InputPurpose::Normal, purpose_of);
                live.pending.secret_hint = hint.into_result().is_ok_and(|hint| {
                    hint.intersects(ContentHint::HiddenText | ContentHint::SensitiveData)
                });
            }
            zwp_input_method_v2::Event::Done => {
                live.serial = live.serial.wrapping_add(1);
                live.shown = live.pending.shown();
            }
            zwp_input_method_v2::Event::Unavailable => {
                warn!("another input method holds the seat");
                if let Binding::Bound(method) = std::mem::replace(&mut live.binding, Binding::Taken)
                {
                    method.destroy();
                }
            }
            _ => {}
        }
        if unavailable {
            state.stop_keys();
        }
        state.publish_input_method();
    }
}

#[cfg(test)]
mod tests {
    use super::{COMMIT_LIMIT, split};

    #[test]
    fn a_long_text_is_cut_at_character_boundaries_within_the_limit() {
        let text = "é".repeat(5000);
        let parts: Vec<&str> = split(&text, COMMIT_LIMIT).collect();
        assert!(parts.iter().all(|part| part.len() <= COMMIT_LIMIT));
        assert_eq!(parts.concat(), text);
        assert_eq!(split("", 10).count(), 0);
    }

    use super::*;

    fn pending(purpose: InputPurpose, secret_hint: bool) -> Pending {
        Pending {
            active: true,
            purpose,
            secret_hint,
            surrounding: Text("hello".into()),
            cursor: 3,
        }
    }

    #[test]
    fn a_normal_field_shows_its_text_and_cursor() {
        let shown = pending(InputPurpose::Email, false).shown();
        assert!(shown.active);
        assert_eq!(shown.purpose, InputPurpose::Email);
        assert_eq!(shown.surrounding, Text("hello".into()));
        assert_eq!(shown.cursor, 3);
    }

    #[test]
    fn a_password_a_pin_and_a_hidden_field_show_no_text() {
        for pending in [
            pending(InputPurpose::Password, false),
            pending(InputPurpose::Pin, false),
            pending(InputPurpose::Normal, true),
        ] {
            let shown = pending.shown();
            assert!(shown.active, "still a field that wants input");
            assert_eq!(shown.surrounding, Text::default());
            assert_eq!(shown.cursor, 0);
        }
    }

    #[test]
    fn a_field_that_lost_the_keyboard_shows_nothing() {
        let mut gone = pending(InputPurpose::Url, false);
        gone.active = false;
        assert_eq!(gone.shown().purpose, InputPurpose::Normal);
        assert_eq!(gone.shown().surrounding, Text::default());
    }

    #[test]
    fn the_policy_decides_what_binds() {
        assert!(!allowed(InputMethodPolicy::Off, true));
        assert!(!allowed(InputMethodPolicy::Touch, false));
        assert!(allowed(InputMethodPolicy::Touch, true));
        assert!(allowed(InputMethodPolicy::Always, false));
    }
}
