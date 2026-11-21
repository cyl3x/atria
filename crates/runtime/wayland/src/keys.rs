//! Keyboard input for Slint: the text Slint expects for a key, and the modifier key events that
//! keep Slint's modifier state in step with the compositor's.

use slint::{SharedString, platform::Key};
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};

/// The text of a key press or repeat for Slint: its `Key` for special keys, otherwise the typed
/// text. Where xkb types a control character (Ctrl+A types "\u{1}") or nothing, the key's own
/// character, so shortcuts reach Slint as the letter with its modifiers. `None` for keys that
/// produce neither, and for a key a compose sequence takes, which sctk reports without text.
pub(crate) fn pressed(keysym: Keysym, utf8: Option<&str>) -> Option<SharedString> {
    special(keysym).map(SharedString::from).or_else(|| {
        let utf8 = utf8?;
        if utf8.is_empty() || utf8.chars().any(char::is_control) {
            character(keysym)
        } else {
            Some(utf8.into())
        }
    })
}

/// The text of a key release for Slint, which sctk reports without text: its `Key` for special
/// keys, otherwise the key's own character; `None` for keys that have neither.
pub(crate) fn released(keysym: Keysym) -> Option<SharedString> {
    special(keysym)
        .map(SharedString::from)
        .or_else(|| character(keysym))
}

fn character(keysym: Keysym) -> Option<SharedString> {
    keysym
        .key_char()
        .filter(|character| !character.is_control())
        .map(SharedString::from)
}

fn special(keysym: Keysym) -> Option<Key> {
    Some(match keysym {
        Keysym::BackSpace => Key::Backspace,
        Keysym::Tab => Key::Tab,
        Keysym::ISO_Left_Tab => Key::Backtab,
        Keysym::Return | Keysym::KP_Enter => Key::Return,
        Keysym::Escape => Key::Escape,
        Keysym::Delete | Keysym::KP_Delete => Key::Delete,
        Keysym::Insert | Keysym::KP_Insert => Key::Insert,
        Keysym::Home | Keysym::KP_Home => Key::Home,
        Keysym::End | Keysym::KP_End => Key::End,
        Keysym::Page_Up | Keysym::KP_Page_Up => Key::PageUp,
        Keysym::Page_Down | Keysym::KP_Page_Down => Key::PageDown,
        Keysym::Up | Keysym::KP_Up => Key::UpArrow,
        Keysym::Down | Keysym::KP_Down => Key::DownArrow,
        Keysym::Left | Keysym::KP_Left => Key::LeftArrow,
        Keysym::Right | Keysym::KP_Right => Key::RightArrow,
        Keysym::Shift_L => Key::Shift,
        Keysym::Shift_R => Key::ShiftR,
        Keysym::Control_L => Key::Control,
        Keysym::Control_R => Key::ControlR,
        Keysym::Alt_L => Key::Alt,
        Keysym::Alt_R | Keysym::ISO_Level3_Shift => Key::AltGr,
        Keysym::Super_L | Keysym::Meta_L => Key::Meta,
        Keysym::Super_R | Keysym::Meta_R => Key::MetaR,
        Keysym::Caps_Lock => Key::CapsLock,
        Keysym::Menu => Key::Menu,
        Keysym::F1 => Key::F1,
        Keysym::F2 => Key::F2,
        Keysym::F3 => Key::F3,
        Keysym::F4 => Key::F4,
        Keysym::F5 => Key::F5,
        Keysym::F6 => Key::F6,
        Keysym::F7 => Key::F7,
        Keysym::F8 => Key::F8,
        Keysym::F9 => Key::F9,
        Keysym::F10 => Key::F10,
        Keysym::F11 => Key::F11,
        Keysym::F12 => Key::F12,
        _ => return None,
    })
}

/// How a key a config sends goes down and up ([`Handle::send_key`](crate::Handle::send_key)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// Pressed and released in one go.
    Tap,
    /// Pressed, with its modifiers pressed before it, and held until a [`Release`](Self::Release).
    Press,
    /// Released, with its modifiers released after it.
    Release,
}

impl KeyAction {
    /// The key events of `text` with `modifiers` as Slint takes them, `true` for a press: the
    /// modifiers go down before the key and up after it.
    pub(crate) fn events(self, modifiers: KeyModifiers, text: &str) -> Vec<(SharedString, bool)> {
        let held = modifiers.keys();
        let mut events = Vec::new();
        if self != Self::Release {
            events.extend(held.iter().map(|key| (SharedString::from(*key), true)));
            events.push((text.into(), true));
        }
        if self != Self::Press {
            events.push((text.into(), false));
            events.extend(
                held.iter()
                    .rev()
                    .map(|key| (SharedString::from(*key), false)),
            );
        }
        events
    }
}

/// The modifiers held for a key a config sends ([`Handle::send_key`](crate::Handle::send_key)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one independent flag per modifier"
)]
pub struct KeyModifiers {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub control: bool,
    /// Alt.
    pub alt: bool,
    /// The logo key.
    pub meta: bool,
}

impl KeyModifiers {
    /// The modifiers held, as the keys Slint tracks them by.
    pub(crate) fn keys(self) -> Vec<Key> {
        Modifier::ALL
            .into_iter()
            .filter(|&modifier| self.holds(modifier))
            .map(Modifier::key)
            .collect()
    }

    fn holds(self, modifier: Modifier) -> bool {
        match modifier {
            Modifier::Shift => self.shift,
            Modifier::Control => self.control,
            Modifier::Alt => self.alt,
            Modifier::Meta => self.meta,
        }
    }

    fn held(&mut self, modifier: Modifier) -> &mut bool {
        match modifier {
            Modifier::Shift => &mut self.shift,
            Modifier::Control => &mut self.control,
            Modifier::Alt => &mut self.alt,
            Modifier::Meta => &mut self.meta,
        }
    }

    /// Records a modifier change Slint is told; `false` when it already knows it.
    fn set(&mut self, modifier: Modifier, pressed: bool) -> bool {
        let held = self.held(modifier);
        let changed = *held != pressed;
        *held = pressed;
        changed
    }

    /// The modifier changes that bring Slint in line with the compositor's state, recorded.
    fn sync(&mut self, modifiers: Modifiers) -> Vec<(Modifier, bool)> {
        Modifier::ALL
            .into_iter()
            .map(|modifier| (modifier, modifier.is_held(modifiers)))
            .filter(|&(modifier, pressed)| self.set(modifier, pressed))
            .collect()
    }

    /// Releases everything held, as when the keyboard leaves.
    fn release_all(&mut self) -> Vec<(Modifier, bool)> {
        self.sync(Modifiers::default())
    }
}

/// A modifier Slint tracks through key events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Modifier {
    Shift,
    Control,
    Alt,
    Meta,
}

impl Modifier {
    const ALL: [Self; 4] = [Self::Shift, Self::Control, Self::Alt, Self::Meta];

    /// The modifier a key press changes, if it's a modifier key.
    pub(crate) fn of(keysym: Keysym) -> Option<Self> {
        match keysym {
            Keysym::Shift_L | Keysym::Shift_R => Some(Self::Shift),
            Keysym::Control_L | Keysym::Control_R => Some(Self::Control),
            Keysym::Alt_L => Some(Self::Alt),
            Keysym::Super_L | Keysym::Super_R | Keysym::Meta_L | Keysym::Meta_R => Some(Self::Meta),
            _ => None,
        }
    }

    /// The key Slint tracks this modifier by.
    pub(crate) fn key(self) -> Key {
        match self {
            Self::Shift => Key::Shift,
            Self::Control => Key::Control,
            Self::Alt => Key::Alt,
            Self::Meta => Key::Meta,
        }
    }

    fn is_held(self, modifiers: Modifiers) -> bool {
        match self {
            Self::Shift => modifiers.shift,
            Self::Control => modifiers.ctrl,
            Self::Alt => modifiers.alt,
            Self::Meta => modifiers.logo,
        }
    }
}

/// Something to tell a window's Slint side about the keyboard.
#[derive(Debug, PartialEq)]
pub(crate) enum Tell<W> {
    /// The window became active or stopped being active.
    Active(W, bool),
    /// Modifier presses and releases, as key events.
    Modifiers(W, Vec<(Modifier, bool)>),
}

/// Which window has the keyboard, and what it has been told: activation and the modifiers held.
///
/// A `leave` takes effect only once the events read with it are dispatched without an `enter` to
/// the same window ([`Focus::settle`]). sway leaves an exclusive layer surface and enters it again
/// in one batch when window focus changes behind it; telling the window then that Alt went up, or
/// deactivating it, which makes Slint forget its modifiers, would close an Alt-Tab switcher.
#[derive(Debug)]
pub(crate) struct Focus<W> {
    current: Option<W>,
    /// Left in the events being dispatched, not yet told.
    left: Option<W>,
    /// What `current`, or `left`, has been told is held.
    forwarded: KeyModifiers,
}

impl<W> Default for Focus<W> {
    fn default() -> Self {
        Self {
            current: None,
            left: None,
            forwarded: KeyModifiers::default(),
        }
    }
}

impl<W: Clone + PartialEq> Focus<W> {
    /// The window with the keyboard; `None` while no window of this platform has it.
    pub(crate) fn current(&self) -> Option<&W> {
        self.current.as_ref()
    }

    /// The keyboard entered `window`. Coming back to the window it just left changes nothing.
    pub(crate) fn enter(&mut self, window: W) -> Vec<Tell<W>> {
        if self.left.as_ref() == Some(&window) {
            self.left = None;
            self.current = Some(window);
            return Vec::new();
        }
        let mut told = self.settle();
        // a window that was hidden while it had the keyboard took its modifiers along
        self.forwarded = KeyModifiers::default();
        told.push(Tell::Active(window.clone(), true));
        self.current = Some(window);
        told
    }

    /// The keyboard left the window that had it; told at [`Focus::settle`].
    pub(crate) fn leave(&mut self) {
        if let Some(window) = self.current.take() {
            self.left = Some(window);
        }
    }

    /// The compositor's modifier state, which follows every `enter`: a modifier held since before
    /// the focus came is pressed here.
    pub(crate) fn modifiers(&mut self, modifiers: Modifiers) -> Vec<Tell<W>> {
        let Some(window) = &self.current else {
            return Vec::new();
        };
        let changes = self.forwarded.sync(modifiers);
        if changes.is_empty() {
            return Vec::new();
        }
        vec![Tell::Modifiers(window.clone(), changes)]
    }

    /// The modifiers held while a window has the keyboard, as it has been told; none while no
    /// window has it.
    pub(crate) fn held(&self) -> KeyModifiers {
        if self.current.is_none() {
            return KeyModifiers::default();
        }
        self.forwarded
    }

    /// Records a modifier key event for the current window; `false` when it already knows.
    pub(crate) fn modifier_key(&mut self, modifier: Modifier, pressed: bool) -> bool {
        self.forwarded.set(modifier, pressed)
    }

    /// After a dispatch: the window the keyboard left and didn't come back to has its modifiers
    /// released and stops being active.
    pub(crate) fn settle(&mut self) -> Vec<Tell<W>> {
        let Some(window) = self.left.take() else {
            return Vec::new();
        };
        let released = self.forwarded.release_all();
        vec![
            Tell::Modifiers(window.clone(), released),
            Tell::Active(window, false),
        ]
    }

    /// `window` was hidden. If it had the keyboard, it stops being active, which clears the
    /// modifiers Slint holds for every window without key events a hidden window's handlers would
    /// act on.
    pub(crate) fn hide(&mut self, window: &W) -> Vec<Tell<W>> {
        let had = self.current.as_ref() == Some(window) || self.left.as_ref() == Some(window);
        if !had {
            return Vec::new();
        }
        if self.current.as_ref() == Some(window) {
            self.current = None;
        }
        if self.left.as_ref() == Some(window) {
            self.left = None;
        }
        self.forwarded = KeyModifiers::default();
        vec![Tell::Active(window.clone(), false)]
    }

    /// The keyboard device went away: as if it left for good.
    pub(crate) fn remove_keyboard(&mut self) -> Vec<Tell<W>> {
        self.leave();
        self.settle()
    }
}

/// Whether the keyboard left a lock surface and no lock surface got it back in the events read
/// together: sway moves it from one lock surface to another in one batch, and a client's layer
/// surface that maps takes it without a lock surface being told anything else.
#[derive(Debug)]
pub(crate) struct LockKeyboard<W> {
    left: Option<W>,
    /// The lock surface's window that had the keyboard when the seat lost its last one.
    away: Option<W>,
}

impl<W> Default for LockKeyboard<W> {
    fn default() -> Self {
        Self {
            left: None,
            away: None,
        }
    }
}

impl<W> LockKeyboard<W> {
    /// The keyboard left the lock surface of `window`.
    pub(crate) fn left(&mut self, window: W) {
        self.left = Some(window);
    }

    /// The keyboard entered a lock surface.
    pub(crate) fn entered(&mut self) {
        self.left = None;
        self.away = None;
    }

    /// The seat has no keyboard any more (unplugged, asleep, switched away): the leave that came
    /// with it is nobody taking the keyboard, but the next keyboard must enter a lock surface.
    pub(crate) fn gone(&mut self) {
        if let Some(window) = self.left.take() {
            self.away = Some(window);
        }
    }

    /// Whether a keyboard that comes back has to enter a lock surface.
    pub(crate) fn is_away(&self) -> bool {
        self.away.is_some()
    }

    /// The compositor has answered the new keyboard: without an `enter` on a lock surface by now,
    /// another client has it.
    pub(crate) fn returned(&mut self) {
        if let Some(window) = self.away.take() {
            self.left = Some(window);
        }
    }

    /// After a dispatch: the lock surface's window the keyboard left for good, if one.
    pub(crate) fn settle(&mut self) -> Option<W> {
        self.left.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(action: KeyAction) -> Vec<(String, bool)> {
        let modifiers = KeyModifiers {
            shift: true,
            control: true,
            ..KeyModifiers::default()
        };
        action
            .events(modifiers, "a")
            .into_iter()
            .map(|(text, pressed)| (text.to_string(), pressed))
            .collect()
    }

    fn named(key: Key) -> String {
        SharedString::from(key).to_string()
    }

    #[test]
    fn a_press_holds_the_key_and_its_modifiers_until_the_release() {
        let (shift, control) = (named(Key::Shift), named(Key::Control));
        assert_eq!(
            events(KeyAction::Press),
            [
                (shift.clone(), true),
                (control.clone(), true),
                ("a".into(), true)
            ]
        );
        assert_eq!(
            events(KeyAction::Release),
            [("a".into(), false), (control, false), (shift, false)]
        );
    }

    #[test]
    fn a_tap_is_a_press_and_a_release() {
        let mut both = events(KeyAction::Press);
        both.extend(events(KeyAction::Release));
        assert_eq!(events(KeyAction::Tap), both);
    }

    #[test]
    fn a_keyboard_that_left_a_lock_surface_for_another_lock_surface_is_not_lost() {
        let mut keyboard = LockKeyboard::default();
        keyboard.left("a");
        keyboard.entered();
        assert_eq!(keyboard.settle(), None);
    }

    #[test]
    fn a_keyboard_that_left_a_lock_surface_for_nothing_of_ours_is_lost_once() {
        let mut keyboard = LockKeyboard::default();
        keyboard.left("a");
        assert_eq!(keyboard.settle(), Some("a"));
        assert_eq!(keyboard.settle(), None);
    }

    #[test]
    fn a_keyboard_that_went_with_the_seats_last_one_is_lost_only_if_the_next_one_goes_elsewhere() {
        let mut keyboard = LockKeyboard::default();
        keyboard.left("a");
        keyboard.gone();
        assert_eq!(keyboard.settle(), None, "nobody has a keyboard");
        assert!(keyboard.is_away());

        keyboard.entered();
        keyboard.returned();
        assert_eq!(keyboard.settle(), None, "it came back to a lock surface");
        assert!(!keyboard.is_away());

        keyboard.left("b");
        keyboard.gone();
        keyboard.returned();
        assert_eq!(
            keyboard.settle(),
            Some("b"),
            "it came back to another client"
        );
        assert_eq!(keyboard.settle(), None);
    }

    #[test]
    fn a_seat_without_a_keyboard_while_no_lock_surface_had_it_expects_nothing() {
        let mut keyboard: LockKeyboard<&str> = LockKeyboard::default();
        keyboard.gone();
        assert!(!keyboard.is_away());
        keyboard.returned();
        assert_eq!(keyboard.settle(), None);
    }

    fn modifiers(alt: bool, shift: bool) -> Modifiers {
        Modifiers {
            alt,
            shift,
            ..Modifiers::default()
        }
    }

    #[test]
    fn sent_modifiers_are_the_keys_slint_tracks() {
        let held = KeyModifiers {
            shift: true,
            alt: true,
            ..KeyModifiers::default()
        };
        assert_eq!(held.keys(), [Key::Shift, Key::Alt]);
        assert_eq!(KeyModifiers::default().keys().len(), 0);
    }

    #[test]
    fn special_keys_map_to_slint_keys() {
        assert_eq!(
            pressed(Keysym::Tab, Some("\t")),
            Some(SharedString::from(Key::Tab))
        );
        assert_eq!(
            pressed(Keysym::ISO_Left_Tab, None),
            Some(SharedString::from(Key::Backtab))
        );
        assert_eq!(
            pressed(Keysym::Alt_L, None),
            Some(SharedString::from(Key::Alt))
        );
        assert_eq!(
            released(Keysym::Return),
            Some(SharedString::from(Key::Return))
        );
    }

    #[test]
    fn printable_keys_send_their_text() {
        assert_eq!(pressed(Keysym::a, Some("a")), Some(SharedString::from("a")));
        assert_eq!(pressed(Keysym::A, Some("A")), Some(SharedString::from("A")));
        assert_eq!(pressed(Keysym::e, Some("é")), Some(SharedString::from("é")));
    }

    #[test]
    fn control_combinations_send_the_key_itself() {
        assert_eq!(
            pressed(Keysym::c, Some("\u{3}")),
            Some(SharedString::from("c"))
        );
        // Ctrl+Shift+Z: xkb's level is already shifted
        assert_eq!(
            pressed(Keysym::Z, Some("\u{1a}")),
            Some(SharedString::from("Z"))
        );
    }

    #[test]
    fn releases_send_the_key_itself() {
        assert_eq!(released(Keysym::a), Some(SharedString::from("a")));
        assert_eq!(released(Keysym::A), Some(SharedString::from("A")));
        assert_eq!(released(Keysym::odiaeresis), Some(SharedString::from("ö")));
    }

    #[test]
    fn keys_without_text_send_nothing() {
        assert_eq!(pressed(Keysym::XF86_AudioMute, Some("")), None);
        assert_eq!(released(Keysym::XF86_AudioMute), None);
        assert_eq!(released(Keysym::dead_acute), None);
        assert_eq!(released(Keysym::KP_Tab), None);
        // a compose sequence took the key
        assert_eq!(pressed(Keysym::a, None), None);
    }

    #[test]
    fn modifiers_held_before_focus_are_pressed_once() {
        let mut forwarded = KeyModifiers::default();
        assert_eq!(
            forwarded.sync(modifiers(true, false)),
            vec![(Modifier::Alt, true)]
        );
        assert_eq!(forwarded.sync(modifiers(true, false)), vec![]);
        // the key event for an already forwarded modifier changes nothing
        assert!(!forwarded.set(Modifier::Alt, true));
    }

    #[test]
    fn a_seen_modifier_key_isnt_synthesized_again() {
        let mut forwarded = KeyModifiers::default();
        assert!(forwarded.set(Modifier::Alt, true));
        assert_eq!(forwarded.sync(modifiers(true, false)), vec![]);
        assert!(forwarded.set(Modifier::Alt, false));
        assert_eq!(forwarded.sync(modifiers(false, false)), vec![]);
    }

    #[test]
    fn leaving_releases_everything_held() {
        let mut forwarded = KeyModifiers::default();
        forwarded.sync(modifiers(true, true));
        assert_eq!(
            forwarded.release_all(),
            vec![(Modifier::Shift, false), (Modifier::Alt, false)]
        );
        assert_eq!(forwarded, KeyModifiers::default());
    }

    fn alt() -> Modifiers {
        modifiers(true, false)
    }

    /// The keyboard on "a" with Alt held, as Slint was told.
    fn holding_alt_in_a() -> Focus<&'static str> {
        let mut focus = Focus::default();
        assert_eq!(focus.enter("a"), [Tell::Active("a", true)]);
        assert_eq!(
            focus.modifiers(alt()),
            [Tell::Modifiers("a", vec![(Modifier::Alt, true)])]
        );
        focus
    }

    #[test]
    fn leaving_and_coming_back_in_one_dispatch_tells_nothing() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        assert_eq!(focus.enter("a"), []);
        assert_eq!(focus.modifiers(alt()), []);
        assert_eq!(focus.settle(), []);
        assert_eq!(focus.current(), Some(&"a"));
    }

    #[test]
    fn a_release_while_away_arrives_with_the_modifiers_after_coming_back() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        assert_eq!(focus.enter("a"), []);
        assert_eq!(
            focus.modifiers(Modifiers::default()),
            [Tell::Modifiers("a", vec![(Modifier::Alt, false)])]
        );
    }

    #[test]
    fn leaving_for_good_releases_and_deactivates_after_the_dispatch() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        assert_eq!(focus.current(), None);
        assert_eq!(
            focus.settle(),
            [
                Tell::Modifiers("a", vec![(Modifier::Alt, false)]),
                Tell::Active("a", false)
            ]
        );
        assert_eq!(focus.settle(), []);
    }

    #[test]
    fn entering_another_window_settles_the_one_left_first() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        assert_eq!(
            focus.enter("b"),
            [
                Tell::Modifiers("a", vec![(Modifier::Alt, false)]),
                Tell::Active("a", false),
                Tell::Active("b", true)
            ]
        );
        assert_eq!(
            focus.modifiers(alt()),
            [Tell::Modifiers("b", vec![(Modifier::Alt, true)])]
        );
    }

    #[test]
    fn held_modifiers_are_those_of_the_window_with_the_keyboard_and_none_after_it_leaves() {
        let mut focus = holding_alt_in_a();
        assert_eq!(
            focus.held(),
            KeyModifiers {
                alt: true,
                ..KeyModifiers::default()
            }
        );
        focus.leave();
        assert_eq!(
            focus.held(),
            KeyModifiers::default(),
            "left, not yet settled"
        );
        focus.settle();
        assert_eq!(focus.held(), KeyModifiers::default());
    }

    #[test]
    fn a_window_entered_with_no_modifiers_event_yet_holds_none() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        focus.enter("b");
        assert_eq!(focus.held(), KeyModifiers::default());
        focus.modifiers(modifiers(false, true));
        assert_eq!(
            focus.held(),
            KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            }
        );
    }

    #[test]
    fn a_second_leave_keeps_what_the_first_left_behind() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        focus.leave();
        assert_eq!(
            focus.settle(),
            [
                Tell::Modifiers("a", vec![(Modifier::Alt, false)]),
                Tell::Active("a", false)
            ]
        );
    }

    #[test]
    fn a_hidden_window_is_deactivated_without_key_events_and_the_next_one_starts_fresh() {
        let mut focus = holding_alt_in_a();
        focus.leave();
        assert_eq!(focus.hide(&"a"), [Tell::Active("a", false)]);
        assert_eq!(focus.settle(), []);
        let mut focus = holding_alt_in_a();
        assert_eq!(focus.hide(&"b"), []);
        assert_eq!(focus.hide(&"a"), [Tell::Active("a", false)]);
        assert_eq!(focus.modifiers(Modifiers::default()), []);
        assert_eq!(focus.enter("a"), [Tell::Active("a", true)]);
        assert_eq!(
            focus.modifiers(alt()),
            [Tell::Modifiers("a", vec![(Modifier::Alt, true)])]
        );
    }
}
