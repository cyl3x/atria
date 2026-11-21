//! The state of a drag that starts in one of the shell's windows, as the compositor tells it, and
//! how it ends for the `DragArea` that started it. Everything here is pure: the machine decides,
//! the caller owns the source, the icon and Slint.
//!
//! The drag is asked for as a request, and the compositor answers with nothing when it takes the
//! start: the only sign is that the pointer leaves the window (a touch drag enters it instead). A
//! start it rejects is a `cancelled` and nothing else, so `cancelled` before that sign, with the
//! button still down, is the one case where the drag goes on inside the window. After the drop the
//! target has [`FINISH_TIMEOUT`] to say it is done, and no drag lives longer than [`WATCHDOG`].

use std::time::{Duration, Instant};

use i_slint_core::items::DragAction;
use wayland_client::protocol::wl_data_device_manager::DndAction;

/// How long a target has to finish after the drop. One that never does would hold the source for
/// good, since the compositor has no bound of its own.
pub(super) const FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a drag lives at most, from its start.
pub(super) const WATCHDOG: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Asked for; the compositor hasn't shown it took the start.
    Requested,
    /// The compositor took the start and the drag is under way.
    Confirmed,
    /// Dropped; the target has until the deadline to finish.
    Dropped(Instant),
}

/// How the drag ended, for the `DragArea` that started it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    /// The drag is over with this action: `None` when it was cancelled, timed out or aborted.
    Report(DragAction),
    /// The compositor rejected the start: the drag goes on in the window.
    InWindow,
}

/// One outgoing drag.
#[derive(Debug)]
pub(super) struct Outgoing {
    phase: Phase,
    /// The last action the compositor chose, which the target's `finish` makes final.
    action: DndAction,
    watchdog: Instant,
}

impl Outgoing {
    /// A drag asked for at `now`.
    pub(super) fn new(now: Instant) -> Self {
        Self {
            phase: Phase::Requested,
            action: DndAction::empty(),
            watchdog: now + WATCHDOG,
        }
    }

    /// The compositor took the start: the pointer left the origin, or a touch drag entered it.
    /// Whether this is the first sign of it.
    pub(super) fn confirmed(&mut self) -> bool {
        let first = self.phase == Phase::Requested;
        if first {
            self.phase = Phase::Confirmed;
        }
        first
    }

    /// The compositor chose `action`.
    pub(super) fn chose(&mut self, action: DndAction) {
        self.action = action;
    }

    /// The compositor dropped the drag on a target at `now`. A drop is also a start that was taken.
    pub(super) fn dropped(&mut self, now: Instant) {
        self.phase = Phase::Dropped(now + FINISH_TIMEOUT);
    }

    /// The target finished: what the drag came to is the last action chosen.
    pub(super) fn finished(&self) -> Ending {
        Ending::Report(map(self.action))
    }

    /// The source was cancelled, and `button_down` says whether the button that started the drag
    /// is still down in the window.
    pub(super) fn cancelled(&self, button_down: bool) -> Ending {
        if self.phase == Phase::Requested && button_down {
            Ending::InWindow
        } else {
            Ending::Report(DragAction::None)
        }
    }

    /// When the drag has to end by itself.
    pub(super) fn deadline(&self) -> Instant {
        match self.phase {
            Phase::Dropped(deadline) => deadline.min(self.watchdog),
            Phase::Requested | Phase::Confirmed => self.watchdog,
        }
    }

    /// Whether the drag ran out of time at `now`.
    pub(super) fn expired(&self, now: Instant) -> bool {
        self.deadline() <= now
    }
}

/// An action as Slint knows it; `ask` and anything else is none.
fn map(action: DndAction) -> DragAction {
    match action {
        DndAction::Copy => DragAction::Copy,
        DndAction::Move => DragAction::Move,
        _ => DragAction::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Instant {
        // a fixed origin that every test shares
        static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *ORIGIN.get_or_init(Instant::now) + Duration::from_secs(seconds)
    }

    #[test]
    fn a_drop_finished_with_the_chosen_action_reports_it() {
        for (chosen, reported) in [
            (DndAction::Copy, DragAction::Copy),
            (DndAction::Move, DragAction::Move),
            (DndAction::empty(), DragAction::None),
            (DndAction::Ask, DragAction::None),
            (DndAction::Copy | DndAction::Move, DragAction::None),
        ] {
            let mut drag = Outgoing::new(at(0));
            drag.confirmed();
            drag.chose(DndAction::Ask);
            drag.chose(chosen);
            drag.dropped(at(1));
            assert_eq!(drag.finished(), Ending::Report(reported), "{chosen:?}");
        }
    }

    #[test]
    fn a_cancel_before_the_start_was_taken_with_the_button_down_goes_on_in_the_window() {
        let drag = Outgoing::new(at(0));
        assert_eq!(drag.cancelled(true), Ending::InWindow);
    }

    #[test]
    fn a_cancel_before_the_start_was_taken_with_the_button_up_reports_none() {
        let drag = Outgoing::new(at(0));
        assert_eq!(drag.cancelled(false), Ending::Report(DragAction::None));
    }

    #[test]
    fn a_cancel_after_the_start_was_taken_reports_none_whatever_the_button_does() {
        let mut drag = Outgoing::new(at(0));
        assert!(drag.confirmed());
        assert!(!drag.confirmed());
        assert_eq!(drag.cancelled(true), Ending::Report(DragAction::None));
        assert_eq!(drag.cancelled(false), Ending::Report(DragAction::None));
        let mut drag = Outgoing::new(at(0));
        drag.dropped(at(1));
        assert_eq!(drag.cancelled(true), Ending::Report(DragAction::None));
    }

    #[test]
    fn a_drop_proves_the_start_was_taken_and_a_late_confirmation_changes_nothing() {
        let mut drag = Outgoing::new(at(0));
        drag.dropped(at(2));
        drag.confirmed();
        assert_eq!(drag.cancelled(true), Ending::Report(DragAction::None));
        assert_eq!(drag.deadline(), at(2) + FINISH_TIMEOUT);
    }

    #[test]
    fn a_target_that_never_finishes_runs_out_ten_seconds_after_the_drop() {
        let mut drag = Outgoing::new(at(0));
        drag.confirmed();
        assert_eq!(drag.deadline(), at(0) + WATCHDOG);
        drag.dropped(at(5));
        assert_eq!(drag.deadline(), at(15));
        assert!(!drag.expired(at(14)));
        assert!(drag.expired(at(15)));
    }

    #[test]
    fn no_drag_outlives_the_watchdog() {
        let mut drag = Outgoing::new(at(0));
        assert!(!drag.expired(at(299)));
        assert!(drag.expired(at(300)));
        // a drop near the end doesn't extend it
        drag.dropped(at(295));
        assert_eq!(drag.deadline(), at(300));
    }

    /// Random drags out against the machine: the compositor's signs and the clock in any order.
    mod fuzz {
        use proptest::{prelude::*, sample::select};

        use super::*;

        #[derive(Debug, Clone)]
        enum Op {
            Confirmed,
            Chose(DndAction),
            Dropped,
            Finished,
            Cancelled(bool),
            /// Seconds pass.
            Tick(u64),
        }

        fn op() -> impl Strategy<Value = Op> {
            let actions = select(vec![
                DndAction::empty(),
                DndAction::Copy,
                DndAction::Move,
                DndAction::Ask,
                DndAction::Copy | DndAction::Move,
            ]);
            prop_oneof![
                2 => Just(Op::Confirmed),
                2 => actions.prop_map(Op::Chose),
                2 => Just(Op::Dropped),
                2 => Just(Op::Finished),
                2 => any::<bool>().prop_map(Op::Cancelled),
                3 => prop_oneof![0u64..20, 280u64..320].prop_map(Op::Tick),
            ]
        }

        proptest! {
            #[test]
            fn any_sequence_of_signs_ends_a_drag_once_and_in_time(ops in proptest::collection::vec(op(), 0..40)) {
                let mut now = 0;
                let mut drag = Some(Outgoing::new(at(0)));
                // what the rules say the drag is
                let (mut taken, mut chosen, mut dropped_at) = (false, DndAction::empty(), None::<u64>);
                let mut endings = 0;
                for op in ops {
                    let Some(machine) = drag.as_mut() else { break };
                    let mut ending = None;
                    match op {
                        Op::Confirmed => {
                            let first = !taken;
                            assert_eq!(machine.confirmed(), first);
                            taken = true;
                        }
                        Op::Chose(action) => {
                            machine.chose(action);
                            chosen = action;
                        }
                        Op::Dropped => {
                            machine.dropped(at(now));
                            taken = true;
                            dropped_at = Some(now);
                        }
                        Op::Finished => ending = Some(machine.finished()),
                        Op::Cancelled(button_down) => {
                            let got = machine.cancelled(button_down);
                            // the window keeps the drag only before the start was taken, button down
                            assert_eq!(got == Ending::InWindow, !taken && button_down);
                            ending = Some(got);
                        }
                        Op::Tick(seconds) => now += seconds,
                    }
                    // the deadline is the drop's, never past the watchdog
                    let watchdog = WATCHDOG.as_secs();
                    let expected = dropped_at.map_or(watchdog, |at| (at + FINISH_TIMEOUT.as_secs()).min(watchdog));
                    assert_eq!(machine.deadline(), at(expected));
                    assert!(machine.deadline() <= at(watchdog));
                    assert_eq!(machine.expired(at(now)), expected <= now);
                    if let Some(ending) = ending {
                        endings += 1;
                        if let Ending::Report(action) = ending && matches!(op, Op::Finished) {
                            assert_eq!(action, map(chosen));
                        }
                        // the drag is over: the caller drops the machine, and it ends no more
                        drag = None;
                    } else if machine.expired(at(now)) {
                        // timed out: the caller reports it cancelled and drops it
                        endings += 1;
                        drag = None;
                    }
                }
                assert!(endings <= 1);
            }
        }
    }
}
