//! The lock's state machine, free of I/O so that its rules can be read and tested in one place.
//!
//! ```text
//! Unlocked -lock-> Locking -locked-> Locked -a method accepts-> Unlocking -unlocked-> Unlocked
//!              refused: Locking -> Unlocked (failure: refused)
//! ```
//!
//! Only [`Machine::accept`], which a method's authentication success reaches, and an accepting
//! [`Machine::end_attempt`] leave `Locked` for `Unlocking`, and only `Unlocking` has the service
//! unlock the compositor: no event, restart or missing state unlocks anything else. A sleep voids
//! a check under way, and an unlock under way ends in a lock again.
//!
//! The machine reads no clock: whoever drives it passes the time in, so the waits after refused
//! answers are tested without waiting.

use std::time::Duration;

use atria_core::ui::{LockScreen, LockState as CompositorLock};
use tokio::time::Instant;

use crate::helper::MethodEnd;
use crate::{LockFailure, LockPhase, LockState};

/// Refused or unchecked answers after which attempts must wait.
const FREE_FAILURES: u32 = 5;

/// How long after a wake-up no answer is taken when it is empty: the key that woke the machine
/// reaches the lock window, and an Enter among them would send the empty field as a wrong
/// password.
const WAKE_GUARD: Duration = Duration::from_secs(1);

/// How long attempts wait after the first of them; it doubles with each failure after.
const FIRST_WAIT: Duration = Duration::from_secs(30);

/// The longest wait.
const LONGEST_WAIT: Duration = Duration::from_secs(600);

/// How long attempts must wait after `failures` refused or unchecked answers of this lock.
fn wait_after(failures: u32) -> Option<Duration> {
    let beyond = failures.checked_sub(FREE_FAILURES)?;
    let doublings = 1_u32.checked_shl(beyond).unwrap_or(u32::MAX);
    Some(FIRST_WAIT.saturating_mul(doublings).min(LONGEST_WAIT))
}

#[derive(Debug, Default, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of a lock, each read on its own"
)]
pub(crate) struct Machine {
    state: LockState,
    /// A previous shell may have left the compositor locked: the marker stays until the compositor
    /// has unlocked after a lock this shell made, so a refused relock is retried.
    owed: bool,
    /// An unlock was under way when the machine went to sleep: the compositor's unlock is followed
    /// by a lock.
    relock: bool,
    /// Answers are refused until then, after too many wrong ones.
    retry_at: Option<Instant>,
    /// Every lock window has drawn its first frame: the lock screen is on screen.
    presented: bool,
    /// When the machine last woke from sleep.
    resumed_at: Option<Instant>,
    /// Between `PrepareForSleep(true)` and the resume: no answer is taken.
    asleep: bool,
}

impl Machine {
    pub(crate) fn state(&self) -> &LockState {
        &self.state
    }

    /// The state to publish at `now`: with the time left before an answer is taken again.
    pub(crate) fn snapshot(&self, now: Instant) -> LockState {
        LockState {
            retry_in: self
                .retry_at
                .map_or(Duration::ZERO, |at| at.saturating_duration_since(now)),
            ..self.state.clone()
        }
    }

    /// When answers are taken again, as the last refusal set it; the time may have passed.
    pub(crate) fn retry_deadline(&self) -> Option<Instant> {
        self.retry_at
    }

    /// When answers are taken again, if that is still to come at `now`.
    pub(crate) fn retry_at(&self, now: Instant) -> Option<Instant> {
        self.retry_at.filter(|at| *at > now)
    }

    /// Whether the machine is between `PrepareForSleep(true)` and the resume.
    pub(crate) fn asleep(&self) -> bool {
        self.asleep
    }

    /// Whether the marker should exist: while a lock is wanted or held, and while one is owed from
    /// before this shell.
    pub(crate) fn marked(&self) -> bool {
        self.owed || self.state.phase != LockPhase::Unlocked
    }

    /// The marker was found at the start: a lock is owed, and wanted now.
    pub(crate) fn owe(&mut self) {
        self.owed = true;
        self.lock();
    }

    /// Wants the lock that is owed, if one is, again: after a refusal, a new config may work.
    pub(crate) fn relock(&mut self) {
        if self.owed {
            self.lock();
        }
    }

    /// Wants the session locked. Ignored unless it's unlocked.
    pub(crate) fn lock(&mut self) {
        if self.state.phase == LockPhase::Unlocked {
            self.begin_lock();
        }
    }

    /// The state of a lock that is wanted and not yet held.
    fn begin_lock(&mut self) {
        self.state = LockState {
            phase: LockPhase::Locking,
            ..LockState::default()
        };
        self.relock = false;
        self.retry_at = None;
        self.presented = false;
    }

    /// The machine is about to sleep, and the session must be locked when it wakes. Not locked:
    /// wants the lock. A check under way is void, its answer counts for nothing, and `true` says
    /// so, for the caller to end it. An unlock under way is followed by a lock.
    pub(crate) fn sleeping(&mut self) -> bool {
        self.asleep = true;
        match self.state.phase {
            LockPhase::Unlocked => self.lock(),
            LockPhase::Locking | LockPhase::Locked => {
                return std::mem::take(&mut self.state.checking);
            }
            LockPhase::Unlocking => self.relock = true,
        }
        false
    }

    /// The compositor's lock changed.
    pub(crate) fn compositor(&mut self, lock: CompositorLock) {
        let state = &mut self.state;
        match (lock, state.phase) {
            // `Unlocking` is waiting for the compositor to unlock, not for it to lock
            (CompositorLock::Locked, LockPhase::Unlocking) => {}
            // the compositor is locked whatever this thinks: stay locked until authenticated
            (CompositorLock::Locked, _) => state.phase = LockPhase::Locked,
            (CompositorLock::Unlocked, LockPhase::Locking) => {
                // the compositor never locked, and says nothing more
                state.phase = LockPhase::Unlocked;
                state.failure = Some(LockFailure::Refused);
            }
            (CompositorLock::Unlocked, LockPhase::Unlocking) if self.relock => {
                // a sleep came during the unlock: the lock is wanted again, and the marker stays
                self.begin_lock();
            }
            (CompositorLock::Unlocked, _) => {
                self.state = LockState::default();
                self.owed = false;
                self.relock = false;
                self.retry_at = None;
                self.presented = false;
            }
            (CompositorLock::Refused, LockPhase::Locking) => {
                state.phase = LockPhase::Unlocked;
                state.failure = Some(LockFailure::Refused);
            }
            (CompositorLock::Refused | CompositorLock::Locking, _) => {}
        }
    }

    /// What the lock windows have of the keyboard and the screen. Reports that come while no lock
    /// is held are stale and count for nothing.
    pub(crate) fn screen(&mut self, screen: LockScreen) {
        if self.state.phase != LockPhase::Unlocked {
            self.state.keyboard_elsewhere = screen.keyboard_elsewhere;
            self.presented = screen.presented;
        }
    }

    /// Whether every lock window has drawn its first frame of this lock.
    pub(crate) fn presented(&self) -> bool {
        self.presented
    }

    /// The machine woke up at `now`.
    pub(crate) fn resumed(&mut self, now: Instant) {
        self.asleep = false;
        self.resumed_at = Some(now);
    }

    /// Starts checking an answer at `now`; `false` when it can't be: not locked, asleep, one is
    /// being checked, too many were wrong and the wait isn't over, or `empty` and the machine woke
    /// a moment ago (the key that woke it sent the empty field; a typed answer goes through).
    pub(crate) fn begin_attempt(&mut self, now: Instant, empty: bool) -> bool {
        if self.state.phase != LockPhase::Locked
            || self.asleep
            || self.state.checking
            || self.retry_at(now).is_some()
            || (empty
                && self
                    .resumed_at
                    .is_some_and(|at| now.saturating_duration_since(at) < WAKE_GUARD))
        {
            return false;
        }
        self.state.checking = true;
        self.state.failure = None;
        true
    }

    /// The typed method's check ended at `now`. A verdict that comes after the lock ended or the
    /// check was voided (`sleeping`) counts for nothing.
    pub(crate) fn end_attempt(&mut self, end: MethodEnd, now: Instant) {
        if !std::mem::take(&mut self.state.checking) {
            return;
        }
        if end == MethodEnd::Authenticated {
            self.accept();
            return;
        }
        self.fail_attempt(
            match end {
                MethodEnd::Refused => LockFailure::WrongSecret,
                _ => LockFailure::Error,
            },
            now,
        );
    }

    /// The typed method's check ran out of time at `now`.
    pub(crate) fn time_out_attempt(&mut self, now: Instant) {
        if std::mem::take(&mut self.state.checking) {
            self.fail_attempt(LockFailure::TimedOut, now);
        }
    }

    fn fail_attempt(&mut self, failure: LockFailure, now: Instant) {
        if self.state.phase != LockPhase::Locked || self.asleep {
            return;
        }
        self.state.failure = Some(failure);
        self.state.failures = self.state.failures.saturating_add(1);
        if let Some(wait) = wait_after(self.state.failures) {
            self.retry_at = Some(now + wait);
        }
    }

    /// A method's authentication succeeded: unlocks from `Locked` unless the machine sleeps, and
    /// is void otherwise. Every unlock goes through here. `true` when it unlocked.
    pub(crate) fn accept(&mut self) -> bool {
        if self.state.phase != LockPhase::Locked || self.asleep {
            return false;
        }
        self.state.phase = LockPhase::Unlocking;
        self.state.failure = None;
        self.state.checking = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked() -> Machine {
        let mut machine = Machine::default();
        machine.lock();
        machine.compositor(CompositorLock::Locked);
        machine
    }

    fn now() -> Instant {
        Instant::now()
    }

    /// A clock the tests move by hand.
    struct Clock(Instant);

    impl Clock {
        fn new() -> Self {
            Self(Instant::now())
        }

        fn after(&self, seconds: u64) -> Instant {
            self.0 + Duration::from_secs(seconds)
        }
    }

    /// Fails `count` answers in a row, a second apart from `from`; returns when the last ended.
    fn fail(machine: &mut Machine, clock: &Clock, from: u64, count: u64) -> u64 {
        for second in from..from + count {
            assert!(
                machine.begin_attempt(clock.after(second), false),
                "attempt {second}"
            );
            machine.end_attempt(MethodEnd::Refused, clock.after(second));
        }
        from + count - 1
    }

    #[test]
    fn a_keyboard_that_went_elsewhere_is_shown_until_the_lock_ends() {
        let elsewhere = LockScreen {
            keyboard_elsewhere: true,
            presented: false,
        };
        let mut machine = Machine::default();
        machine.screen(elsewhere);
        assert!(!machine.state().keyboard_elsewhere, "no lock, no report");

        let mut machine = locked();
        machine.screen(elsewhere);
        assert!(machine.state().keyboard_elsewhere);
        machine.screen(LockScreen {
            keyboard_elsewhere: false,
            presented: false,
        });
        assert!(!machine.state().keyboard_elsewhere, "taken back");

        machine.screen(elsewhere);
        machine.compositor(CompositorLock::Unlocked);
        assert_eq!(machine.state(), &LockState::default());
    }

    #[test]
    fn five_wrong_answers_are_free_and_then_the_wait_doubles_up_to_ten_minutes() {
        let clock = Clock::new();
        let mut machine = locked();
        let mut at = 0;
        let mut waits = Vec::new();
        for _ in 0..12 {
            assert!(machine.begin_attempt(clock.after(at), false));
            machine.end_attempt(MethodEnd::Refused, clock.after(at));
            let wait = machine.snapshot(clock.after(at)).retry_in.as_secs();
            waits.push(wait);
            at += wait;
        }
        assert_eq!(waits, [0, 0, 0, 0, 30, 60, 120, 240, 480, 600, 600, 600]);
    }

    #[test]
    fn the_time_left_counts_down_and_the_wake_up_is_at_its_end() {
        let clock = Clock::new();
        let mut machine = locked();
        let last = fail(&mut machine, &clock, 0, 5);
        let fifth = clock.after(last);
        assert_eq!(machine.snapshot(fifth).retry_in, Duration::from_secs(30));
        assert_eq!(
            machine.snapshot(clock.after(last + 20)).retry_in,
            Duration::from_secs(10)
        );
        assert_eq!(
            machine.snapshot(clock.after(last + 31)).retry_in,
            Duration::ZERO
        );
        assert_eq!(machine.retry_at(fifth), Some(clock.after(last + 30)));
        assert_eq!(machine.retry_deadline(), Some(clock.after(last + 30)));
        assert_eq!(
            machine.retry_at(clock.after(last + 30)),
            None,
            "nothing to wake for once it is over"
        );
    }

    #[test]
    fn a_wait_ends_on_time_and_a_right_answer_after_it_unlocks() {
        let clock = Clock::new();
        let mut machine = locked();
        let last = fail(&mut machine, &clock, 0, 5);
        assert!(!machine.begin_attempt(clock.after(last + 10), false));
        assert!(machine.begin_attempt(clock.after(last + 30), false));
        machine.end_attempt(MethodEnd::Authenticated, clock.after(last + 30));
        assert_eq!(machine.state().phase, LockPhase::Unlocking);
    }

    #[test]
    fn a_new_lock_starts_without_a_wait() {
        let clock = Clock::new();
        let mut machine = locked();
        let last = fail(&mut machine, &clock, 0, 5);
        machine.compositor(CompositorLock::Unlocked);
        machine.lock();
        machine.compositor(CompositorLock::Locked);
        assert_eq!(machine.snapshot(clock.after(last)).retry_in, Duration::ZERO);
        assert!(machine.begin_attempt(clock.after(last), false));
    }

    #[test]
    fn sleeping_during_a_check_voids_it_and_a_late_ok_unlocks_nothing() {
        let mut machine = locked();
        assert!(machine.begin_attempt(now(), false));
        assert!(machine.sleeping(), "a check was under way");
        assert!(!machine.state().checking);
        machine.end_attempt(MethodEnd::Authenticated, now());
        assert_eq!(machine.state().phase, LockPhase::Locked);
        assert_eq!(machine.state().failures, 0, "nothing is counted");
        assert_eq!(machine.state().failure, None);
        assert!(!machine.begin_attempt(now(), false), "asleep");
        machine.resumed(now());
        assert!(
            machine.begin_attempt(now(), false),
            "the next answer is taken after the resume"
        );
        machine.end_attempt(MethodEnd::Authenticated, now());
        assert_eq!(machine.state().phase, LockPhase::Unlocking);
    }

    #[test]
    fn sleeping_while_locked_without_a_check_changes_nothing_and_unlocked_wants_the_lock() {
        let mut machine = locked();
        assert!(!machine.sleeping());
        assert_eq!(machine.state().phase, LockPhase::Locked);

        let mut machine = Machine::default();
        assert!(!machine.sleeping());
        assert_eq!(machine.state().phase, LockPhase::Locking);
    }

    #[test]
    fn sleeping_during_an_unlock_locks_again_once_the_compositor_unlocked() {
        let mut machine = locked();
        assert!(machine.accept());
        assert!(!machine.sleeping());
        assert_eq!(
            machine.state().phase,
            LockPhase::Unlocking,
            "the unlock goes on"
        );

        machine.compositor(CompositorLock::Unlocked);
        assert_eq!(
            machine.state().phase,
            LockPhase::Locking,
            "straight to a new lock"
        );
        assert!(machine.marked());
        machine.compositor(CompositorLock::Locked);
        assert_eq!(machine.state().phase, LockPhase::Locked);

        // and the relock is spent: the next unlock ends
        machine.resumed(now());
        assert!(machine.accept());
        machine.compositor(CompositorLock::Unlocked);
        assert_eq!(machine.state(), &LockState::default());
        assert!(!machine.marked());
    }

    #[test]
    fn the_lock_screen_is_presented_once_its_windows_drew_and_a_new_lock_starts_over() {
        let drew = LockScreen {
            keyboard_elsewhere: false,
            presented: true,
        };
        let mut machine = Machine::default();
        machine.screen(drew);
        assert!(!machine.presented(), "no lock, no report");

        machine.lock();
        machine.screen(drew);
        assert!(machine.presented(), "also before the compositor locked");
        machine.compositor(CompositorLock::Locked);
        assert!(machine.presented());

        machine.compositor(CompositorLock::Unlocked);
        machine.lock();
        assert!(!machine.presented(), "the next lock draws its own windows");
    }

    #[test]
    fn a_lock_made_again_after_a_sleep_during_an_unlock_starts_unpresented() {
        let mut machine = locked();
        machine.screen(LockScreen {
            keyboard_elsewhere: false,
            presented: true,
        });
        assert!(machine.accept());
        machine.sleeping();
        machine.compositor(CompositorLock::Unlocked);
        assert_eq!(machine.state().phase, LockPhase::Locking);
        assert!(!machine.presented());
    }

    #[test]
    fn a_lock_goes_through_the_compositor() {
        let mut machine = Machine::default();
        assert_eq!(machine.state().phase, LockPhase::Unlocked);
        machine.lock();
        assert_eq!(machine.state().phase, LockPhase::Locking);
        machine.compositor(CompositorLock::Locked);
        assert_eq!(machine.state().phase, LockPhase::Locked);
    }

    #[test]
    fn only_an_accepting_end_unlocks() {
        let mut machine = locked();
        assert!(machine.begin_attempt(now(), false));
        machine.end_attempt(MethodEnd::Refused, now());
        assert_eq!(machine.state().phase, LockPhase::Locked);
        assert_eq!(machine.state().failure, Some(LockFailure::WrongSecret));
        assert_eq!(machine.state().failures, 1);
        assert!(machine.begin_attempt(now(), false));
        assert_eq!(machine.state().failure, None);
        machine.end_attempt(MethodEnd::Authenticated, now());
        assert_eq!(machine.state().phase, LockPhase::Unlocking);
        machine.compositor(CompositorLock::Unlocked);
        assert_eq!(machine.state(), &LockState::default());
    }

    #[test]
    fn a_failed_or_unavailable_check_is_an_error_and_never_an_unlock() {
        for end in [MethodEnd::Failed, MethodEnd::Unavailable] {
            let mut machine = locked();
            assert!(machine.begin_attempt(now(), false));
            machine.end_attempt(end, now());
            assert_eq!(machine.state().phase, LockPhase::Locked, "{end:?}");
            assert_eq!(machine.state().failure, Some(LockFailure::Error));
        }
    }

    /// Every event the machine takes, in every order up to four: nothing but an acceptance from
    /// `Locked` reaches `Unlocking`.
    #[test]
    fn nothing_but_an_acceptance_reaches_unlocking() {
        #[derive(Clone, Copy, Debug)]
        enum Event {
            Lock,
            Locking,
            Locked,
            Refused,
            Unlocked,
            Sleeping,
            Resumed,
            Relock,
            Begin,
            Refuse,
            Fail,
            Accept,
            Authenticate,
        }
        use Event::*;
        const EVENTS: [Event; 13] = [
            Lock,
            Locking,
            Locked,
            Refused,
            Unlocked,
            Sleeping,
            Resumed,
            Relock,
            Begin,
            Refuse,
            Fail,
            Accept,
            Authenticate,
        ];
        fn apply(machine: &mut Machine, event: Event) -> bool {
            match event {
                Lock => machine.lock(),
                Locking => machine.compositor(CompositorLock::Locking),
                Locked => machine.compositor(CompositorLock::Locked),
                Refused => machine.compositor(CompositorLock::Refused),
                Unlocked => machine.compositor(CompositorLock::Unlocked),
                Sleeping => {
                    machine.sleeping();
                }
                Resumed => machine.resumed(now()),
                Relock => machine.relock(),
                Begin => {
                    machine.begin_attempt(now(), false);
                }
                Refuse => machine.end_attempt(MethodEnd::Refused, now()),
                Fail => machine.end_attempt(MethodEnd::Failed, now()),
                Accept => return machine.accept(),
                Authenticate => machine.end_attempt(MethodEnd::Authenticated, now()),
            }
            false
        }
        fn walk(machine: &Machine, trail: &mut Vec<Event>, depth: usize) {
            if depth == 0 {
                return;
            }
            for event in EVENTS {
                let mut next = machine.clone();
                let before = next.state.clone();
                trail.push(event);
                apply(&mut next, event);
                let unlocked = next.state.phase == LockPhase::Unlocking
                    && before.phase != LockPhase::Unlocking;
                if unlocked {
                    assert!(
                        before.phase == LockPhase::Locked
                            && !machine.asleep
                            && (matches!(event, Accept)
                                || before.checking && matches!(event, Authenticate)),
                        "{trail:?} unlocked"
                    );
                }
                walk(&next, trail, depth - 1);
                trail.pop();
            }
        }
        walk(&Machine::default(), &mut Vec::new(), 4);
    }

    #[test]
    fn an_acceptance_counts_only_from_locked_and_awake() {
        let mut machine = Machine::default();
        assert!(!machine.accept(), "unlocked");
        machine.lock();
        assert!(!machine.accept(), "locking");
        machine.compositor(CompositorLock::Locked);
        machine.sleeping();
        assert!(!machine.accept(), "asleep");
        machine.resumed(now());
        assert!(machine.accept());
        assert!(!machine.accept(), "unlocking");
    }

    #[test]
    fn an_answer_after_the_lock_ended_unlocks_nothing() {
        let mut machine = locked();
        assert!(machine.begin_attempt(now(), false));
        machine.compositor(CompositorLock::Unlocked);
        machine.end_attempt(MethodEnd::Authenticated, now());
        assert_eq!(machine.state(), &LockState::default());
    }

    #[test]
    fn attempts_are_taken_only_while_locked_and_one_at_a_time() {
        let mut machine = Machine::default();
        assert!(!machine.begin_attempt(now(), false));
        machine.lock();
        assert!(
            !machine.begin_attempt(now(), false),
            "not before the compositor locked"
        );
        machine.compositor(CompositorLock::Locked);
        assert!(machine.begin_attempt(now(), false));
        assert!(!machine.begin_attempt(now(), false));
        machine.end_attempt(MethodEnd::Authenticated, now());
        assert!(!machine.begin_attempt(now(), false), "not once unlocking");
    }

    #[test]
    fn a_refused_lock_says_so_and_a_new_lock_clears_it() {
        let mut machine = Machine::default();
        machine.lock();
        machine.compositor(CompositorLock::Refused);
        assert_eq!(machine.state().phase, LockPhase::Unlocked);
        assert_eq!(machine.state().failure, Some(LockFailure::Refused));
        machine.lock();
        assert_eq!(machine.state().failure, None);
    }

    #[test]
    fn a_compositor_that_is_locked_keeps_the_session_locked() {
        // the service lost its state while the compositor stayed locked
        let mut machine = Machine::default();
        machine.compositor(CompositorLock::Locked);
        assert_eq!(machine.state().phase, LockPhase::Locked);
    }

    #[test]
    fn a_lock_while_locked_changes_nothing() {
        let mut machine = locked();
        assert!(machine.begin_attempt(now(), false));
        machine.end_attempt(MethodEnd::Failed, now());
        let before = machine.state().clone();
        machine.lock();
        assert_eq!(machine.state(), &before);
    }

    #[test]
    fn the_compositor_ending_the_lock_ends_it() {
        let mut machine = locked();
        machine.compositor(CompositorLock::Unlocked);
        assert_eq!(machine.state().phase, LockPhase::Unlocked);
    }

    #[test]
    fn a_refused_relock_keeps_the_marker_and_is_retried() {
        let mut machine = Machine::default();
        machine.owe();
        assert_eq!(machine.state().phase, LockPhase::Locking);
        machine.compositor(CompositorLock::Refused);
        assert_eq!(machine.state().phase, LockPhase::Unlocked);
        assert!(machine.marked(), "the compositor may still be locked");
        machine.relock();
        assert_eq!(machine.state().phase, LockPhase::Locking);
        machine.compositor(CompositorLock::Locked);
        assert!(machine.marked());
        machine.compositor(CompositorLock::Unlocked);
        assert!(!machine.marked(), "only the compositor's unlock clears it");
    }

    #[test]
    fn a_refused_lock_that_nothing_owed_leaves_no_marker() {
        let mut machine = Machine::default();
        machine.lock();
        assert!(machine.marked());
        machine.compositor(CompositorLock::Refused);
        assert!(!machine.marked());
        machine.relock();
        assert_eq!(
            machine.state().phase,
            LockPhase::Unlocked,
            "nothing is owed"
        );
    }

    #[test]
    fn a_relock_that_never_locked_keeps_the_marker_when_the_compositor_says_unlocked() {
        let mut machine = Machine::default();
        machine.owe();
        machine.compositor(CompositorLock::Unlocked);
        assert!(machine.marked());
    }

    #[test]
    fn an_empty_answer_in_the_first_second_after_a_wake_up_is_dropped_and_a_typed_one_is_not() {
        let clock = Clock::new();
        let mut machine = locked();
        machine.resumed(clock.0);
        assert!(!machine.begin_attempt(clock.0, true));
        assert!(!machine.begin_attempt(clock.0 + Duration::from_millis(900), true));
        assert!(machine.begin_attempt(clock.0 + Duration::from_millis(1000), true));
        assert_eq!(machine.state().failures, 0, "a dropped one is no failure");

        let mut machine = locked();
        machine.resumed(clock.0);
        assert!(
            machine.begin_attempt(clock.0, false),
            "a typed answer goes through"
        );
    }

    #[test]
    fn no_answer_is_taken_between_the_sleep_and_the_resume_and_a_late_verdict_counts_for_nothing() {
        let clock = Clock::new();
        let mut machine = locked();
        assert!(machine.begin_attempt(clock.0, false));
        assert!(machine.sleeping(), "the check under way is void");
        assert!(!machine.begin_attempt(clock.0, false), "asleep");
        assert!(!machine.begin_attempt(clock.0, true), "asleep");
        machine.end_attempt(MethodEnd::Authenticated, clock.0);
        assert_eq!(
            machine.state().phase,
            LockPhase::Locked,
            "a late acceptance unlocks nothing"
        );

        // a verdict that arrives while asleep, for a check begun before the flag
        let mut machine = locked();
        assert!(machine.begin_attempt(clock.0, false));
        machine.asleep = true;
        machine.end_attempt(MethodEnd::Authenticated, clock.0);
        assert_eq!(machine.state().phase, LockPhase::Locked);

        machine.resumed(clock.0);
        assert!(machine.begin_attempt(clock.0 + Duration::from_secs(2), false));
    }
}
