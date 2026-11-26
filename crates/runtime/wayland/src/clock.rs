//! When the event loop moves Slint's animation clock.
//!
//! Slint keeps every animated property it evaluated since its clock last moved dependent on the
//! clock, zero-length animations and ones that end in that evaluation included; one that finished
//! earlier is not (patch 0007 in vendor/patches/i-slint-core). Each move redraws the windows of
//! the dependent ones once more, so a window that drew an update drew it twice when the frame
//! callback right after it moved the clock. The loop moves the clock
//! at most once a wake-up, and only where something may need the new time: before the first event
//! that reaches Slint, while an animation runs, when a timer is due, and before a frame. Wake-ups
//! for frame callbacks, or for events of other queues (Mesa's buffer releases), leave it.
//!
//! An animation starts at the clock's time when its property is evaluated after the change (patch
//! 0001 in vendor/patches/i-slint-core: unpatched Slint anchors it at the first change since the
//! last evaluation, which a window that isn't drawn keeps from its last
//! hide, so a fade-in on showing it again ended before its first frame). A window is drawn in the
//! wake-up of the change, or at its first frame after one, and both come after a move: an event
//! moves the clock before it reaches Slint, and moved only at the next iteration, the clock is as
//! old as the last wake-up that moved it, and an animation the event starts after a pause would
//! skip that long.

use i_slint_core::{
    animations::{Instant, update_animations},
    context::with_global_context,
};
use slint::PlatformError;

/// What the loop saw since the clock last moved. UI thread only.
#[derive(Debug)]
pub(crate) struct Clock {
    /// Events other than frame callbacks arrived; the first iteration counts as one.
    events: bool,
    /// An event moved the clock during the dispatch that runs or ran last.
    moved: bool,
    /// Frame callbacks in the Wayland dispatch that runs.
    frame_callbacks: usize,
}

/// What the start of an iteration does with the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// An event of the last dispatch moved it.
    Moved,
    /// It moves now.
    Move,
    /// It stays, unless a frame follows.
    Still,
}

impl Clock {
    pub(crate) fn new() -> Self {
        Self {
            events: true,
            moved: false,
            frame_callbacks: 0,
        }
    }

    /// Whether the clock moves before an event reaches Slint: for the first of a wake-up.
    pub(crate) fn event(&mut self) -> bool {
        !std::mem::replace(&mut self.moved, true)
    }

    /// Counts a frame callback the Wayland dispatch delivered.
    pub(crate) fn frame_callback(&mut self) {
        self.frame_callbacks = self.frame_callbacks.saturating_add(1);
    }

    /// Ends a Wayland dispatch that delivered `events`, frame callbacks included.
    pub(crate) fn dispatched(&mut self, events: usize) {
        if events > std::mem::take(&mut self.frame_callbacks) {
            self.events = true;
        }
    }

    /// What the start of an iteration does with the clock, given whether an animation runs and
    /// whether a timer is due. Takes what was noted, so the next iteration starts afresh.
    pub(crate) fn start(&mut self, animating: bool, timer_due: bool) -> Start {
        let events = std::mem::take(&mut self.events);
        if std::mem::take(&mut self.moved) {
            Start::Moved
        } else if events || animating || timer_due {
            Start::Move
        } else {
            Start::Still
        }
    }
}

/// Moves Slint's animation clock to now, without running its timers or `changed` handlers.
pub(crate) fn move_slint_clock() {
    // Slint's own reading of the time, so its next move never goes back; there is always a context
    // while the platform's event loop runs, and without one nothing animates
    let _no_context = with_global_context(
        || Err(PlatformError::NoPlatform),
        |context| update_animations(Instant::now(context)),
    );
}

/// Runs Slint's timers that are due, without moving its animation clock.
pub(crate) fn run_due_timers() {
    // as in `move_slint_clock`; without a context there are no timers
    let _no_context = with_global_context(
        || Err(PlatformError::NoPlatform),
        |context| context.maybe_activate_timers(Instant::now(context)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock past its first iteration, with nothing noted.
    fn settled() -> Clock {
        let mut clock = Clock::new();
        assert_eq!(clock.start(false, false), Start::Move);
        clock
    }

    #[test]
    fn the_first_iteration_moves_it() {
        assert_eq!(Clock::new().start(false, false), Start::Move);
    }

    #[test]
    fn frame_callbacks_alone_leave_it() {
        let mut clock = settled();
        clock.frame_callback();
        clock.frame_callback();
        clock.dispatched(2);
        assert_eq!(clock.start(false, false), Start::Still);
        // a wake-up for another queue's events dispatches none of the platform's
        clock.dispatched(0);
        assert_eq!(clock.start(false, false), Start::Still);
    }

    #[test]
    fn an_event_moves_it_before_it_reaches_slint_once_a_wake_up() {
        let mut clock = settled();
        assert!(clock.event());
        assert!(!clock.event());
        clock.dispatched(2);
        assert_eq!(clock.start(false, false), Start::Moved);
        // the next wake-up's first event moves it again
        assert!(clock.event());
    }

    #[test]
    fn a_moved_clock_stays_for_the_rest_of_the_iteration() {
        let mut clock = settled();
        assert!(clock.event());
        assert_eq!(clock.start(true, true), Start::Moved);
        assert_eq!(clock.start(false, false), Start::Still);
    }

    #[test]
    fn other_events_move_it_at_the_next_iteration() {
        let mut clock = settled();
        clock.frame_callback();
        clock.dispatched(2);
        assert_eq!(clock.start(false, false), Start::Move);
        assert_eq!(clock.start(false, false), Start::Still);
    }

    #[test]
    fn frame_callbacks_are_counted_per_dispatch() {
        let mut clock = settled();
        clock.frame_callback();
        clock.dispatched(1);
        // the earlier dispatch's callback doesn't excuse this one's event
        clock.dispatched(1);
        assert_eq!(clock.start(false, false), Start::Move);
    }

    #[test]
    fn animations_and_due_timers_move_it() {
        let mut clock = settled();
        assert_eq!(clock.start(true, false), Start::Move);
        assert_eq!(clock.start(false, true), Start::Move);
        assert_eq!(clock.start(false, false), Start::Still);
    }
}
