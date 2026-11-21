//! The `Inhibit` calls that haven't been undone: cookies, who holds them, and the caps.

use crate::state::{Inhibitor, InhibitorSource};

/// How many inhibitors are held at once; over it `Inhibit` fails.
pub(crate) const MAX_HELD: usize = 256;
/// How many one sender holds, so that a client that never undoes its calls leaves room for others.
const MAX_PER_SENDER: usize = 32;

#[derive(Debug, PartialEq, Eq)]
struct Held {
    cookie: u32,
    sender: String,
    application: String,
    reason: String,
}

/// What `Inhibit` calls hold, oldest first.
#[derive(Debug, Default)]
pub(crate) struct HeldSet {
    held: Vec<Held>,
    last_cookie: u32,
}

impl HeldSet {
    /// Holds an inhibitor for `sender` and returns its cookie, which is never 0 (clients take that
    /// for failure) nor one in use; `None` over [`MAX_HELD`], or [`MAX_PER_SENDER`] for `sender`.
    pub(crate) fn inhibit(&mut self, sender: &str, application: &str, reason: &str) -> Option<u32> {
        let of_sender = self
            .held
            .iter()
            .filter(|held| held.sender == sender)
            .count();
        if self.held.len() >= MAX_HELD || of_sender >= MAX_PER_SENDER {
            return None;
        }
        let cookie = loop {
            self.last_cookie = self.last_cookie.wrapping_add(1);
            if self.last_cookie != 0
                && !self.held.iter().any(|held| held.cookie == self.last_cookie)
            {
                break self.last_cookie;
            }
        };
        self.held.push(Held {
            cookie,
            sender: sender.to_owned(),
            application: application.to_owned(),
            reason: reason.to_owned(),
        });
        Some(cookie)
    }

    /// Releases `cookie` if `sender` holds it; whether it did. Another sender's cookie stays.
    pub(crate) fn release(&mut self, sender: &str, cookie: u32) -> bool {
        let before = self.held.len();
        self.held
            .retain(|held| !(held.cookie == cookie && held.sender == sender));
        self.held.len() != before
    }

    /// Releases everything `sender` holds; whether anything.
    pub(crate) fn release_all(&mut self, sender: &str) -> bool {
        let before = self.held.len();
        self.held.retain(|held| held.sender != sender);
        self.held.len() != before
    }

    /// Drops every inhibitor; the cookie counter goes on, so a cookie isn't given twice.
    pub(crate) fn forget_all(&mut self) {
        self.held.clear();
    }

    /// Who holds anything, each once.
    pub(crate) fn senders(&self) -> Vec<String> {
        let mut senders: Vec<String> = self.held.iter().map(|held| held.sender.clone()).collect();
        senders.sort_unstable();
        senders.dedup();
        senders
    }

    /// Whether `sender` holds anything.
    pub(crate) fn holds(&self, sender: &str) -> bool {
        self.held.iter().any(|held| held.sender == sender)
    }

    /// The held inhibitors, newest first.
    pub(crate) fn rows(&self) -> impl Iterator<Item = Inhibitor> + '_ {
        self.held.iter().rev().map(|held| Inhibitor {
            application: held.application.clone(),
            reason: held.reason.clone(),
            source: InhibitorSource::ScreenSaver,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_ends_with_its_own_sender_only() {
        let mut held = HeldSet::default();
        let cookie = held.inhibit(":1.5", "mpv", "playing").unwrap();

        assert!(!held.release(":1.6", cookie));
        assert!(held.holds(":1.5"));
        assert!(held.release(":1.5", cookie));
        assert!(!held.holds(":1.5"));
        assert!(!held.release(":1.5", cookie));
    }

    #[test]
    fn a_sender_that_leaves_takes_all_its_cookies() {
        let mut held = HeldSet::default();
        held.inhibit(":1.5", "a", "").unwrap();
        held.inhibit(":1.6", "b", "").unwrap();
        held.inhibit(":1.5", "c", "").unwrap();

        assert!(held.release_all(":1.5"));
        assert!(!held.release_all(":1.5"));
        let names: Vec<_> = held.rows().map(|row| row.application).collect();
        assert_eq!(names, ["b"]);
    }

    #[test]
    fn forgetting_all_keeps_the_counter_going() {
        let mut held = HeldSet::default();
        let first = held.inhibit(":1.5", "a", "").unwrap();
        held.forget_all();
        assert!(!held.holds(":1.5"));
        assert_ne!(held.inhibit(":1.5", "a", "").unwrap(), first);
    }

    #[test]
    fn rows_are_newest_first() {
        let mut held = HeldSet::default();
        held.inhibit(":1.5", "old", "").unwrap();
        held.inhibit(":1.6", "new", "").unwrap();

        let names: Vec<_> = held.rows().map(|row| row.application).collect();
        assert_eq!(names, ["new", "old"]);
    }

    #[test]
    fn cookies_skip_zero_and_those_in_use() {
        let mut held = HeldSet {
            last_cookie: u32::MAX - 1,
            ..HeldSet::default()
        };
        let first = held.inhibit(":1.5", "a", "").unwrap();
        // wraps past 0
        let second = held.inhibit(":1.5", "b", "").unwrap();
        assert_eq!((first, second), (u32::MAX, 1));

        held.last_cookie = 0;
        // 1 is in use
        assert_eq!(held.inhibit(":1.5", "c", ""), Some(2));
    }

    #[test]
    fn the_caps_hold() {
        let mut held = HeldSet::default();
        for sender in 0..MAX_HELD / MAX_PER_SENDER {
            for _ in 0..MAX_PER_SENDER {
                held.inhibit(&format!(":1.{sender}"), "a", "").unwrap();
            }
        }
        assert_eq!(held.inhibit(":1.999", "one more", ""), None);
    }

    #[test]
    fn one_sender_leaves_room_for_others() {
        let mut held = HeldSet::default();
        for _ in 0..MAX_PER_SENDER {
            held.inhibit(":1.5", "leaky player", "").unwrap();
        }
        assert_eq!(held.inhibit(":1.5", "leaky player", ""), None);
        assert!(held.inhibit(":1.6", "another", "").is_some());
    }
}
