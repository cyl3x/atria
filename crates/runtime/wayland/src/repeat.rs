//! Key repeat, timed by the platform: wlroots compositors (sway) send the seat's rate and delay
//! (`wl_keyboard.repeat_info`) and leave repeating a held key to the client. A compositor that
//! repeats keys itself sends `repeated` key events, which take the same path to Slint.
//!
//! The timer is a deadline in the event loop's timeout, so no key held means no wake-ups. Which
//! keys repeat is the keymap's to say; sctk keeps its compiled keymap to itself, so its text is
//! compiled again here, on a thread of its own, since a compile takes milliseconds the dispatch
//! must not wait.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use smithay_client_toolkit::seat::keyboard::RepeatInfo;
use xkbcommon::xkb;

/// The shortest time between two repeats: a seat that asks for more than a thousand a second
/// gets a thousand, and the loop doesn't spin.
const SHORTEST_INTERVAL: Duration = Duration::from_millis(1);

/// The highest xkb key code read from a keymap: evdev's codes end at 767, 775 in xkb's count.
const HIGHEST_KEY_CODE: u32 = 0xfff;

/// How a held key repeats, from the seat's `repeat_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rate {
    /// From the press to the first repeat.
    delay: Duration,
    /// Between two repeats.
    interval: Duration,
}

impl Rate {
    /// The rate `info` gives; `None` when the seat repeats no key (a rate of 0).
    pub(crate) fn of(info: RepeatInfo) -> Option<Self> {
        match info {
            RepeatInfo::Repeat { rate, delay } => Some(Self {
                delay: Duration::from_millis(u64::from(delay)),
                interval: (Duration::from_secs(1) / rate.get()).max(SHORTEST_INTERVAL),
            }),
            RepeatInfo::Disable => None,
        }
    }
}

/// The key that repeats, and when it repeats next.
#[derive(Debug)]
struct Held<K> {
    /// The key's code in the `wl_keyboard` events.
    code: u32,
    key: K,
    due: Instant,
}

/// The repeat of the seat's keyboard: at most one key repeats, the one pressed last of those the
/// keymap repeats. UI thread only.
#[derive(Debug)]
pub(crate) struct KeyRepeat<K> {
    rate: Option<Rate>,
    held: Option<Held<K>>,
}

impl<K> Default for KeyRepeat<K> {
    fn default() -> Self {
        Self {
            rate: None,
            held: None,
        }
    }
}

impl<K: Clone> KeyRepeat<K> {
    /// The seat's rate, for the presses that follow; `None` also ends a repeat.
    pub(crate) fn set_rate(&mut self, rate: Option<Rate>) {
        self.rate = rate;
        if rate.is_none() {
            self.held = None;
        }
    }

    /// The key `code` went down at `now`. One that `repeats` repeats `key` after the delay, in
    /// place of the key that repeated; one that doesn't leaves the repeat as it is, as a modifier
    /// pressed while a letter is held does.
    pub(crate) fn press(&mut self, code: u32, key: K, repeats: bool, now: Instant) {
        let Some(rate) = self.rate.filter(|_| repeats) else {
            return;
        };
        self.held = now
            .checked_add(rate.delay)
            .map(|due| Held { code, key, due });
    }

    /// The key `code` went up: its repeat ends.
    pub(crate) fn release(&mut self, code: u32) {
        if self.held.as_ref().is_some_and(|held| held.code == code) {
            self.held = None;
        }
    }

    /// Ends the repeat: the keyboard left the window or went away, its keymap changed, or the
    /// session locks.
    pub(crate) fn stop(&mut self) {
        self.held = None;
    }

    /// How long from `now` until the held key repeats; `None` while none does, so the loop sleeps
    /// until an event.
    pub(crate) fn due_in(&self, now: Instant) -> Option<Duration> {
        self.held
            .as_ref()
            .map(|held| held.due.saturating_duration_since(now))
    }

    /// The held key, when its repeat is due at `now`, with the next one set. A loop that comes
    /// late gets one repeat, not the ones it missed.
    pub(crate) fn due(&mut self, now: Instant) -> Option<K> {
        let rate = self.rate?;
        let held = self.held.as_mut().filter(|held| held.due <= now)?;
        let key = held.key.clone();
        let next = held
            .due
            .checked_add(rate.interval)
            .filter(|next| *next > now)
            .or_else(|| now.checked_add(rate.interval));
        match next {
            Some(next) => held.due = next,
            None => self.held = None,
        }
        Some(key)
    }
}

/// Which keys the keyboard's keymap repeats, by their code in the `wl_keyboard` events.
#[derive(Debug, Default)]
pub(crate) struct RepeatingKeys(Arc<Mutex<Compiled>>);

#[derive(Debug, Default)]
struct Compiled {
    /// Counts the keymaps learnt: a compile that ends after a newer keymap came is dropped.
    keymaps: u64,
    /// Whether each key code repeats, for the latest keymap; empty until it is compiled.
    repeats: Vec<bool>,
}

fn lock(compiled: &Mutex<Compiled>) -> MutexGuard<'_, Compiled> {
    // the compile thread only assigns under the lock, so a poisoned one holds whole values
    compiled.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RepeatingKeys {
    /// Learns which keys `keymap` (its text) repeats, on a thread that ends with the compile.
    /// Until then no key repeats: a press within those milliseconds doesn't.
    pub(crate) fn learn(&self, keymap: String) {
        let number = {
            let mut compiled = lock(&self.0);
            compiled.keymaps = compiled.keymaps.wrapping_add(1);
            compiled.repeats.clear();
            compiled.keymaps
        };
        let shared = Arc::clone(&self.0);
        let spawned = std::thread::Builder::new()
            .name("keymap".into())
            .spawn(move || {
                let repeats = repeating(keymap);
                let mut compiled = lock(&shared);
                if compiled.keymaps == number {
                    compiled.repeats = repeats;
                }
            });
        if let Err(error) = spawned {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no keymap thread, so no key repeats"
            );
        }
    }

    /// Whether the key `code` repeats; `false` while the keymap is being compiled.
    pub(crate) fn repeats(&self, code: u32) -> bool {
        let Ok(index) = usize::try_from(code) else {
            return false;
        };
        lock(&self.0).repeats.get(index).copied().unwrap_or(false)
    }
}

/// Whether each key code of the `wl_keyboard` events repeats in `keymap`; empty when the text
/// doesn't compile.
fn repeating(keymap: String) -> Vec<bool> {
    // the binding's conversion to a C string can't take a NUL inside
    if keymap.contains('\0') {
        return Vec::new();
    }
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let Some(keymap) = xkb::Keymap::new_from_string(
        &context,
        keymap,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::COMPILE_NO_FLAGS,
    ) else {
        return Vec::new();
    };
    // xkb counts the `wl_keyboard` codes from 8
    let highest = keymap.max_keycode().raw().min(HIGHEST_KEY_CODE);
    (8..=highest)
        .map(|code| keymap.key_repeats(xkb::Keycode::new(code)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    const A: u32 = 30;
    const B: u32 = 48;
    const SHIFT: u32 = 42;
    const MS: Duration = Duration::from_millis(1);

    /// A delay of 300 ms and 25 repeats a second, as sway's defaults.
    fn sway() -> Option<Rate> {
        Rate::of(RepeatInfo::Repeat {
            rate: NonZeroU32::new(25)?,
            delay: 300,
        })
    }

    fn repeat() -> (KeyRepeat<&'static str>, Instant) {
        let mut repeat = KeyRepeat::default();
        repeat.set_rate(sway());
        (repeat, Instant::now())
    }

    #[test]
    fn a_held_key_repeats_after_the_delay_then_at_the_rate() {
        let (mut repeat, start) = repeat();
        repeat.press(A, "a", true, start);
        assert_eq!(repeat.due_in(start), Some(300 * MS));
        assert_eq!(repeat.due(start + 299 * MS), None);
        assert_eq!(repeat.due(start + 300 * MS), Some("a"));
        assert_eq!(repeat.due_in(start + 300 * MS), Some(40 * MS));
        assert_eq!(repeat.due(start + 339 * MS), None);
        assert_eq!(repeat.due(start + 340 * MS), Some("a"));
        assert_eq!(repeat.due(start + 380 * MS), Some("a"));
    }

    #[test]
    fn no_key_held_sets_no_timer() {
        let (mut repeat, start) = repeat();
        assert_eq!(repeat.due_in(start), None);
        repeat.press(A, "a", true, start);
        repeat.release(A);
        assert_eq!(repeat.due_in(start), None);
        assert_eq!(repeat.due(start + Duration::from_secs(5)), None);
    }

    #[test]
    fn its_release_ends_the_repeat_and_another_keys_does_not() {
        let (mut repeat, start) = repeat();
        repeat.press(A, "a", true, start);
        repeat.release(B);
        assert_eq!(repeat.due(start + 300 * MS), Some("a"));
        repeat.release(A);
        assert_eq!(repeat.due(start + 340 * MS), None);
    }

    #[test]
    fn a_second_repeating_key_takes_over_and_a_key_that_doesnt_repeat_leaves_it() {
        let (mut repeat, start) = repeat();
        repeat.press(A, "a", true, start);
        repeat.press(SHIFT, "shift", false, start + 100 * MS);
        assert_eq!(repeat.due(start + 300 * MS), Some("a"));
        repeat.press(B, "b", true, start + 310 * MS);
        assert_eq!(repeat.due(start + 400 * MS), None, "b's own delay");
        assert_eq!(repeat.due(start + 610 * MS), Some("b"));
        repeat.release(A);
        assert_eq!(repeat.due(start + 650 * MS), Some("b"), "only b repeats");
    }

    #[test]
    fn focus_loss_or_a_keymap_change_ends_the_repeat() {
        let (mut repeat, start) = repeat();
        repeat.press(A, "a", true, start);
        repeat.stop();
        assert_eq!(repeat.due_in(start), None);
        assert_eq!(repeat.due(start + 300 * MS), None);
    }

    #[test]
    fn a_seat_with_a_rate_of_zero_repeats_nothing_and_ends_a_repeat() {
        assert_eq!(Rate::of(RepeatInfo::Disable), None);
        let (mut repeat, start) = repeat();
        repeat.press(A, "a", true, start);
        repeat.set_rate(None);
        assert_eq!(repeat.due_in(start), None);
        repeat.press(A, "a", true, start);
        assert_eq!(repeat.due_in(start), None);
    }

    #[test]
    fn nothing_repeats_before_the_seat_tells_its_rate() {
        let mut repeat = KeyRepeat::default();
        let start = Instant::now();
        repeat.press(A, "a", true, start);
        assert_eq!(repeat.due_in(start), None);
    }

    #[test]
    fn a_late_loop_gets_one_repeat_not_the_ones_it_missed() {
        let (mut repeat, start) = repeat();
        repeat.press(A, "a", true, start);
        let late = start + Duration::from_secs(2);
        assert_eq!(repeat.due(late), Some("a"));
        assert_eq!(repeat.due(late), None);
        assert_eq!(repeat.due_in(late), Some(40 * MS));
    }

    #[test]
    fn a_rate_beyond_a_thousand_a_second_is_a_thousand() {
        let fast = Rate::of(RepeatInfo::Repeat {
            rate: NonZeroU32::MAX,
            delay: 0,
        });
        let (mut repeat, start) = repeat();
        repeat.set_rate(fast);
        repeat.press(A, "a", true, start);
        assert_eq!(repeat.due(start), Some("a"));
        assert_eq!(repeat.due_in(start), Some(MS));
    }

    /// A keymap without includes: `a` repeats, Shift doesn't.
    const KEYMAP: &str = r#"
        xkb_keymap {
            xkb_keycodes "test" {
                minimum = 8;
                maximum = 255;
                <AC01> = 38;
                <LFSH> = 50;
            };
            xkb_types "test" {
                type "ONE_LEVEL" {
                    modifiers = none;
                    level_name[Level1] = "Any";
                };
            };
            xkb_compatibility "test" {
            };
            xkb_symbols "test" {
                key <AC01> { repeat = Yes, [ a ] };
                key <LFSH> { repeat = No, [ Shift_L ] };
            };
        };
    "#;

    #[test]
    fn the_keymap_says_which_key_codes_repeat() {
        let repeats = repeating(KEYMAP.to_owned());
        assert_eq!(repeats.get(A as usize), Some(&true));
        assert_eq!(repeats.get(SHIFT as usize), Some(&false));
        assert_eq!(repeats.len(), SHIFT as usize + 1, "up to its highest key");
    }

    #[test]
    fn a_keymap_that_does_not_compile_repeats_nothing() {
        assert_eq!(repeating("not a keymap".to_owned()), Vec::<bool>::new());
        assert_eq!(repeating("a\0b".to_owned()), Vec::<bool>::new());
    }

    #[test]
    fn keys_repeat_once_the_keymap_is_compiled_and_not_while_a_newer_one_is() {
        let keys = RepeatingKeys::default();
        assert!(!keys.repeats(A));
        keys.learn(KEYMAP.to_owned());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !keys.repeats(A) {
            assert!(Instant::now() < deadline, "the keymap compiles");
            std::thread::yield_now();
        }
        assert!(!keys.repeats(SHIFT));
        assert!(!keys.repeats(u32::MAX));
        keys.learn("not a keymap".to_owned());
        assert!(!keys.repeats(A), "until the new keymap is compiled");
    }
}
