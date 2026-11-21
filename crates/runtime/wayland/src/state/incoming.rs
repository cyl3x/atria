//! The state of a drag that comes into one of the shell's windows, as the compositor tells it, and
//! what the window side does with each step. Everything here is pure: the machine decides, the
//! caller reads, dispatches to Slint and answers the compositor.
//!
//! A drag has an `enter`, `motion`s and a `leave` or a `drop`. The content comes through a pipe
//! the source fills when asked, so the first move reaches Slint only once the reads are done: until
//! then the motions only keep the last position. A read that finishes after the drag moved on
//! (another `enter`, a `leave`) belongs to an older generation and is ignored.

use i_slint_core::items::{AllowedDragActions, DragAction};
use wayland_client::protocol::wl_data_device_manager::DndAction;

/// What the caller does next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Step {
    /// Nothing.
    Nothing,
    /// Tell Slint the drag is over the window at this position.
    Move((f64, f64)),
    /// Tell Slint the drag left the window.
    Leave,
    /// Tell Slint the drag was dropped.
    Drop((f64, f64)),
    /// Accept no type; nothing is dispatched.
    Reject,
    /// The compositor dropped what was never accepted: destroy the offer without `finish`.
    Abandon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The reads are pending.
    Reading,
    /// The content is there and Slint has been sent a move.
    Hovering,
    /// Nothing is taken: no wanted type, a barred window, a read that failed, a window that went.
    Rejected,
}

/// What was last told to the compositor to accept.
pub(super) type Told = (&'static str, DragAction);

/// What the compositor is told after Slint answered a move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Tell {
    /// The same as last time: nothing.
    Same,
    /// This type and action are taken.
    Accept(Told),
    /// Nothing is taken.
    Refuse,
}

/// One incoming drag.
#[derive(Debug)]
pub(super) struct Incoming {
    generation: u64,
    phase: Phase,
    position: (f64, f64),
    told: Option<Told>,
}

impl Incoming {
    /// A drag entered at `position`; `readable` says whether it offers a type the window takes and
    /// may be taken now (not while the session is locked, not by a window that takes no input).
    pub(super) fn enter(generation: u64, position: (f64, f64), readable: bool) -> (Self, Step) {
        let (phase, step) = if readable {
            (Phase::Reading, Step::Nothing)
        } else {
            (Phase::Rejected, Step::Reject)
        };
        (
            Self {
                generation,
                phase,
                position,
                told: None,
            },
            step,
        )
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the reads are the ones this drag waits for.
    pub(super) fn reading(&self, generation: u64) -> bool {
        self.phase == Phase::Reading && self.generation == generation
    }

    /// The pointer of the drag moved.
    pub(super) fn motion(&mut self, position: (f64, f64)) -> Step {
        self.position = position;
        match self.phase {
            Phase::Hovering => Step::Move(position),
            Phase::Reading | Phase::Rejected => Step::Nothing,
        }
    }

    /// The reads of `generation` ended with content (`readable`) or without. One of an older
    /// drag changes nothing.
    pub(super) fn read_done(&mut self, generation: u64, readable: bool) -> Step {
        if !self.reading(generation) {
            return Step::Nothing;
        }
        if readable {
            self.phase = Phase::Hovering;
            Step::Move(self.position)
        } else {
            self.phase = Phase::Rejected;
            Step::Reject
        }
    }

    /// Slint answered the last move with `answer`: what to tell the compositor, which is nothing
    /// when it is what it was last told.
    pub(super) fn answered(&mut self, answer: Option<Told>) -> Tell {
        if self.told == answer {
            return Tell::Same;
        }
        self.told = answer;
        answer.map_or(Tell::Refuse, Tell::Accept)
    }

    /// The drag left, or went with its window, the session lock or a hide: nothing is taken from
    /// here on, and Slint is told it left if it was told of the drag.
    pub(super) fn end(&mut self) -> Step {
        let step = match self.phase {
            Phase::Hovering => Step::Leave,
            Phase::Reading | Phase::Rejected => Step::Nothing,
        };
        self.phase = Phase::Rejected;
        self.told = None;
        step
    }

    /// What the compositor was last told to accept.
    pub(super) fn told(&self) -> Option<Told> {
        self.told
    }

    /// The compositor dropped the drag.
    pub(super) fn drop_performed(&self) -> Step {
        match self.phase {
            Phase::Hovering if self.told.is_some() => Step::Drop(self.position),
            _ => Step::Abandon,
        }
    }
}

/// The actions a source allows as Slint's: copy and move when the source says so, copy when it
/// says nothing (a source of an older version), never `ask` and never link, which Wayland has no
/// word for.
pub(super) fn allowed(source_actions: DndAction) -> AllowedDragActions {
    if source_actions.is_empty() {
        return AllowedDragActions {
            copy: true,
            move_: false,
            link: false,
        };
    }
    AllowedDragActions {
        copy: source_actions.contains(DndAction::Copy),
        move_: source_actions.contains(DndAction::Move),
        link: false,
    }
}

/// An action as the compositor knows it; a `link` or `none` is none.
pub(super) fn wire(action: DragAction) -> DndAction {
    match action {
        DragAction::Copy => DndAction::Copy,
        DragAction::Move => DndAction::Move,
        _ => DndAction::empty(),
    }
}

/// Whether the drop may be finished: the window took it with an action and the compositor chose
/// a real one. A `finish` after `none` or `ask`, or without an accepted type, is a protocol error
/// that ends the connection.
pub(super) fn may_finish(returned: Option<DragAction>, selected: DndAction) -> bool {
    matches!(returned, Some(DragAction::Copy | DragAction::Move))
        && (selected == DndAction::Copy || selected == DndAction::Move)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: (f64, f64) = (3.0, 4.0);
    const TEXT: Told = ("text/plain", DragAction::Copy);

    fn reading() -> Incoming {
        let (incoming, step) = Incoming::enter(7, AT, true);
        assert_eq!(step, Step::Nothing);
        incoming
    }

    #[test]
    fn a_drag_that_takes_nothing_is_rejected_at_once() {
        let (mut incoming, step) = Incoming::enter(1, AT, false);
        assert_eq!(step, Step::Reject);
        assert_eq!(incoming.end(), Step::Nothing);
        assert_eq!(incoming.drop_performed(), Step::Abandon);
    }

    #[test]
    fn motions_while_reading_keep_only_the_last_position() {
        let mut incoming = reading();
        assert_eq!(incoming.motion((5.0, 5.0)), Step::Nothing);
        assert_eq!(incoming.motion((6.0, 7.0)), Step::Nothing);
        assert_eq!(incoming.read_done(7, true), Step::Move((6.0, 7.0)));
        assert_eq!(incoming.motion((8.0, 9.0)), Step::Move((8.0, 9.0)));
    }

    #[test]
    fn a_read_that_found_nothing_rejects_and_later_motions_do_nothing() {
        let mut incoming = reading();
        assert_eq!(incoming.read_done(7, false), Step::Reject);
        assert_eq!(incoming.motion((1.0, 1.0)), Step::Nothing);
        assert_eq!(incoming.end(), Step::Nothing);
    }

    #[test]
    fn a_read_of_an_older_drag_is_ignored() {
        let mut incoming = reading();
        assert_eq!(incoming.read_done(6, true), Step::Nothing);
        assert_eq!(incoming.read_done(8, false), Step::Nothing);
        assert!(incoming.reading(7));
        // the right one still counts, once
        assert_eq!(incoming.read_done(7, true), Step::Move(AT));
        assert_eq!(incoming.read_done(7, true), Step::Nothing);
    }

    #[test]
    fn leaving_tells_slint_only_when_it_was_told_of_the_drag() {
        let mut incoming = reading();
        assert_eq!(incoming.end(), Step::Nothing);
        let mut incoming = reading();
        incoming.read_done(7, true);
        assert_eq!(incoming.end(), Step::Leave);
        // once, and nothing is taken afterwards
        assert_eq!(incoming.end(), Step::Nothing);
        assert_eq!(incoming.motion((9.0, 9.0)), Step::Nothing);
        assert_eq!(incoming.drop_performed(), Step::Abandon);
    }

    #[test]
    fn the_compositor_hears_a_change_of_answer_only() {
        let mut incoming = reading();
        incoming.read_done(7, true);
        // nothing accepted before and nothing now
        assert_eq!(incoming.answered(None), Tell::Same);
        assert_eq!(incoming.answered(Some(TEXT)), Tell::Accept(TEXT));
        assert_eq!(incoming.answered(Some(TEXT)), Tell::Same);
        assert_eq!(
            incoming.answered(Some(("text/plain", DragAction::Move))),
            Tell::Accept(("text/plain", DragAction::Move))
        );
        assert_eq!(incoming.answered(None), Tell::Refuse);
        assert_eq!(incoming.answered(None), Tell::Same);
    }

    #[test]
    fn a_drop_is_dispatched_only_for_a_drag_the_window_accepted() {
        let mut incoming = reading();
        incoming.read_done(7, true);
        assert_eq!(incoming.drop_performed(), Step::Abandon);
        incoming.answered(Some(TEXT));
        assert_eq!(incoming.drop_performed(), Step::Drop(AT));
    }

    #[test]
    fn a_drop_before_the_content_is_read_is_abandoned() {
        let incoming = reading();
        assert_eq!(incoming.drop_performed(), Step::Abandon);
    }

    #[test]
    fn the_sources_actions_become_the_windows_and_never_ask_or_link() {
        let both = allowed(DndAction::Copy | DndAction::Move | DndAction::Ask);
        assert_eq!((both.copy, both.move_, both.link), (true, true, false));
        let only_move = allowed(DndAction::Move);
        assert_eq!(
            (only_move.copy, only_move.move_, only_move.link),
            (false, true, false)
        );
        let none_given = allowed(DndAction::empty());
        assert_eq!(
            (none_given.copy, none_given.move_, none_given.link),
            (true, false, false)
        );
        let ask_only = allowed(DndAction::Ask);
        assert!(!ask_only.any());
    }

    #[test]
    fn the_answer_reaches_the_compositor_as_one_action_or_none() {
        assert_eq!(wire(DragAction::Copy), DndAction::Copy);
        assert_eq!(wire(DragAction::Move), DndAction::Move);
        assert_eq!(wire(DragAction::Link), DndAction::empty());
        assert_eq!(wire(DragAction::None), DndAction::empty());
    }

    #[test]
    fn a_drop_is_finished_only_with_a_real_action_on_both_sides() {
        use DragAction::{Copy, Link, Move, None as Nothing};
        let selected = [
            DndAction::empty(),
            DndAction::Copy,
            DndAction::Move,
            DndAction::Ask,
            DndAction::Copy | DndAction::Move,
        ];
        let returned = [None, Some(Nothing), Some(Copy), Some(Move), Some(Link)];
        for returned in returned {
            for selected in selected {
                let expected = matches!(returned, Some(Copy | Move))
                    && matches!(selected, DndAction::Copy | DndAction::Move);
                assert_eq!(
                    may_finish(returned, selected),
                    expected,
                    "{returned:?} with {selected:?}"
                );
            }
        }
    }

    /// Random drags against the machine: what a window and a compositor can do in any order,
    /// including an enter before the last drag left and a read of another generation.
    mod fuzz {
        use proptest::{prelude::*, sample::select};

        use super::*;

        #[derive(Debug, Clone)]
        enum Op {
            Enter(bool),
            Motion(f64, f64),
            Leave,
            Drop,
            /// A read ended: of the drag's generation (0), an older one (1) or a newer one (2).
            Read(u8, bool),
            Answer(Option<Told>),
        }

        fn op() -> impl Strategy<Value = Op> {
            let told = prop_oneof![
                Just(None),
                Just(Some(("text/plain", DragAction::Copy))),
                Just(Some(("text/plain", DragAction::Move))),
                Just(Some(("text/uri-list", DragAction::Copy))),
            ];
            prop_oneof![
                2 => any::<bool>().prop_map(Op::Enter),
                4 => (-1e4f64..1e4, -1e4f64..1e4).prop_map(|(x, y)| Op::Motion(x, y)),
                2 => Just(Op::Leave),
                1 => Just(Op::Drop),
                4 => (select(vec![0u8, 0, 0, 1, 2]), any::<bool>()).prop_map(|(age, ok)| Op::Read(age, ok)),
                3 => told.prop_map(Op::Answer),
            ]
        }

        /// What a drag is expected to be, from what it was told.
        struct Model {
            machine: Incoming,
            generation: u64,
            position: (f64, f64),
            /// The reads are pending.
            waiting: bool,
            /// Slint was told of the drag and not that it left.
            hovering: bool,
            told: Option<Told>,
            leaves: u32,
        }

        impl Model {
            fn check(&self) {
                assert_eq!(self.machine.reading(self.generation), self.waiting);
                // a read of any other generation is never the one waited for
                for other in [self.generation.wrapping_sub(1), self.generation + 1] {
                    assert!(!self.machine.reading(other));
                }
                assert_eq!(self.machine.told(), self.told);
                assert!(self.leaves <= 1, "the drag left {} times", self.leaves);
            }

            /// `end` is called whatever the state, repeatedly.
            fn end(&mut self) {
                let step = self.machine.end();
                if self.hovering {
                    assert_eq!(step, Step::Leave);
                    self.leaves += 1;
                } else {
                    assert_eq!(step, Step::Nothing);
                }
                self.hovering = false;
                self.waiting = false;
                self.told = None;
                // nothing is pending or taken once the drag is over
                assert_eq!(self.machine.told(), None);
            }
        }

        fn enter(generation: u64, readable: bool) -> Model {
            let (machine, step) = Incoming::enter(generation, AT, readable);
            assert_eq!(
                step,
                if readable {
                    Step::Nothing
                } else {
                    Step::Reject
                }
            );
            Model {
                machine,
                generation,
                position: AT,
                waiting: readable,
                hovering: false,
                told: None,
                leaves: 0,
            }
        }

        proptest! {
            #[test]
            fn any_sequence_of_drag_events_keeps_the_rules(ops in proptest::collection::vec(op(), 0..60)) {
                let mut generation = 0;
                let mut current: Option<Model> = None;
                for op in ops {
                    if let Op::Enter(readable) = op {
                        // a second enter before the first left: the old one ends first
                        if let Some(old) = current.as_mut() {
                            old.end();
                            old.check();
                        }
                        generation += 1;
                        current = Some(enter(generation, readable));
                        continue;
                    }
                    let Some(drag) = current.as_mut() else {
                        continue;
                    };
                    match op {
                        Op::Enter(_) => {}
                        Op::Motion(x, y) => {
                            let step = drag.machine.motion((x, y));
                            drag.position = (x, y);
                            assert_eq!(step, if drag.hovering { Step::Move((x, y)) } else { Step::Nothing });
                        }
                        Op::Leave => drag.end(),
                        Op::Drop => {
                            let step = drag.machine.drop_performed();
                            let expected = if drag.hovering && drag.told.is_some() {
                                Step::Drop(drag.position)
                            } else {
                                Step::Abandon
                            };
                            assert_eq!(step, expected);
                            // asking again changes nothing
                            assert_eq!(drag.machine.drop_performed(), expected);
                            // the drag is over: one end, and the machine is gone
                            drag.check();
                            current = None;
                            continue;
                        }
                        Op::Read(age, readable) => {
                            let read = match age {
                                0 => drag.generation,
                                1 => drag.generation.wrapping_sub(1),
                                _ => drag.generation + 1,
                            };
                            let step = drag.machine.read_done(read, readable);
                            if age == 0 && drag.waiting {
                                drag.waiting = false;
                                if readable {
                                    drag.hovering = true;
                                    assert_eq!(step, Step::Move(drag.position));
                                } else {
                                    assert_eq!(step, Step::Reject);
                                }
                            } else {
                                assert_eq!(step, Step::Nothing);
                            }
                        }
                        Op::Answer(answer) => {
                            let tell = drag.machine.answered(answer);
                            let expected = if drag.told == answer {
                                Tell::Same
                            } else {
                                answer.map_or(Tell::Refuse, Tell::Accept)
                            };
                            assert_eq!(tell, expected);
                            drag.told = answer;
                        }
                    }
                    drag.check();
                }
            }
        }
    }
}
