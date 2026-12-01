//! What the methods are doing: one slot per method, and the rules for starting, pausing and ending
//! its conversations. The slots hold no process: a slot with a run is a helper the service keeps
//! as a work item under the run's serial, and ending the run stops it. The driver reads no clock;
//! `now` comes in with each call, and [`Driver::wakeup`] says when it wants the next one.
//!
//! - A **typed** method (the password) starts when the first answer comes, and never by itself:
//!   no helper, timer or deadline exists before it. The helper asks its questions and each answer
//!   is one line to it, so a stack with a second prompt is answered in turn.
//! - A **passive** method runs while the session is locked and awake, starts
//!   again after activity, waits [`Timing::backoff`] after a stop, and is exhausted after
//!   [`REFUSALS`] refusals, which stand in for the `pam_faillock` its stack doesn't have.
//! - The first success unlocks and ends every other run.

use std::time::Duration;

use atria_core::Secret;
use tokio::process::ChildStdin;
use tokio::time::Instant;

use crate::LockPhase;
use crate::helper::{self, MethodEnd};
use crate::machine::Machine;
use crate::methods::{MethodSpec, Timing};
use crate::state::{MessageKind, MethodState, MethodStatus, Notice, Prompt};

/// Refusals of one passive method after which it is exhausted for the lock.
pub(crate) const REFUSALS: u32 = 3;

/// The most notices the typed method keeps.
const MAX_NOTICES: usize = 16;

/// A helper under way.
pub(crate) struct Run {
    pub(crate) serial: u64,
    stop_at: Instant,
    stdin: Option<ChildStdin>,
    /// The answer that started a typed method, which goes out at its first question.
    pending: Option<Secret>,
}

pub(crate) struct Slot {
    pub(crate) spec: MethodSpec,
    /// Why the method can't run, when it can't: it is unavailable for good.
    unusable: Option<String>,
    state: MethodState,
    message: Option<Notice>,
    refusals: u32,
    /// Not before: the gap after a start, the backoff after a stop.
    earliest: Option<Instant>,
    pub(crate) run: Option<Run>,
    /// The typed method: the question it waits at.
    prompt: Option<Prompt>,
    /// The typed method: what its modules said.
    notices: Vec<Notice>,
}

impl Slot {
    fn fresh(&mut self) {
        self.run = None;
        self.state = if self.unusable.is_none() {
            MethodState::Idle
        } else {
            MethodState::Unavailable
        };
        self.message = self.unusable.clone().map(|text| Notice {
            kind: MessageKind::Error,
            text,
        });
        self.refusals = 0;
        self.earliest = None;
        self.prompt = None;
        self.notices.clear();
    }
}

pub(crate) struct Driver {
    slots: Vec<Slot>,
    /// Whether the passive methods are wanted: the session is locked and awake.
    wanted: bool,
    serial: u64,
    timing: Timing,
}

impl Driver {
    /// A driver for `specs`; `usable` says whether a method can run, or why not.
    pub(crate) fn new(
        specs: &[MethodSpec],
        timing: Timing,
        usable: impl Fn(&MethodSpec) -> Result<(), String>,
    ) -> Self {
        let slots = specs
            .iter()
            .map(|spec| {
                let mut slot = Slot {
                    unusable: usable(spec).err(),
                    spec: spec.clone(),
                    state: MethodState::Idle,
                    message: None,
                    refusals: 0,
                    earliest: None,
                    run: None,
                    prompt: None,
                    notices: Vec::new(),
                };
                slot.fresh();
                slot
            })
            .collect();
        Self {
            slots,
            wanted: false,
            serial: 0,
            timing,
        }
    }

    /// The passive methods as the lock shows them.
    pub(crate) fn statuses(&self) -> Vec<MethodStatus> {
        self.slots
            .iter()
            .filter(|slot| slot.spec.passive)
            .map(|slot| MethodStatus {
                id: slot.spec.id.clone(),
                label: slot.spec.label.clone(),
                state: slot.state,
                message: slot.message.clone(),
            })
            .collect()
    }

    fn typed(&self) -> Option<&Slot> {
        self.slots.iter().find(|slot| !slot.spec.passive)
    }

    /// The typed method's question: the one it waits at, else its label.
    pub(crate) fn prompt(&self) -> Prompt {
        self.typed().map_or_else(Prompt::default, |slot| {
            slot.prompt.clone().unwrap_or_else(|| Prompt {
                label: slot.spec.label.clone(),
                echo: false,
            })
        })
    }

    /// Whether the typed method waits for an answer at a question.
    pub(crate) fn awaiting(&self) -> bool {
        self.typed().is_some_and(|slot| slot.prompt.is_some())
    }

    /// Whether the typed method has a helper.
    pub(crate) fn typed_running(&self) -> bool {
        self.typed().is_some_and(|slot| slot.run.is_some())
    }

    /// What the typed method's modules said.
    pub(crate) fn notices(&self) -> Vec<Notice> {
        self.typed()
            .map(|slot| slot.notices.clone())
            .unwrap_or_default()
    }

    /// The helpers that run, as `(index, serial, spec)`.
    pub(crate) fn runs(&self) -> impl Iterator<Item = (usize, u64, &MethodSpec)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| Some((index, slot.run.as_ref()?.serial, &slot.spec)))
    }

    /// The standard input of the helper `(index, serial)`, while it is the method's run.
    pub(crate) fn stdin(&mut self, index: usize, serial: u64) -> Option<&mut ChildStdin> {
        let run = self.slots.get_mut(index)?.run.as_mut()?;
        (run.serial == serial)
            .then_some(run.stdin.as_mut())
            .flatten()
    }

    /// The one wake-up the methods have: a deadline, or a passive method's gated start. `None` at
    /// rest.
    pub(crate) fn wakeup(&self) -> Option<Instant> {
        self.slots
            .iter()
            .filter_map(|slot| match &slot.run {
                Some(run) => Some(run.stop_at),
                None if self.wanted
                    && slot.spec.passive
                    && slot.unusable.is_none()
                    && slot.state == MethodState::Idle =>
                {
                    slot.earliest
                }
                None => None,
            })
            .min()
    }

    fn start(&mut self, index: usize, now: Instant) {
        self.serial += 1;
        let serial = self.serial;
        let (deadline, gap) = (self.timing.deadline, self.timing.gap);
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        slot.run = Some(Run {
            serial,
            stop_at: now + deadline,
            stdin: None,
            pending: None,
        });
        slot.state = MethodState::Active;
        slot.message = None;
        slot.earliest = Some(now + gap);
    }

    /// Ends a helper from outside (not wanted, asleep, the deadline): it is stopped, and a passive
    /// one waits the backoff before it starts again.
    fn stop(&mut self, index: usize, now: Instant, state: MethodState) {
        let backoff = self.timing.backoff;
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        if slot.run.take().is_some() {
            slot.earliest = slot.earliest.max(Some(now + backoff));
        }
        slot.prompt = None;
        slot.state = state;
    }

    fn indexes(&self) -> Range {
        0..self.slots.len()
    }

    /// Starts and stops the passive methods as the lock wants: `wanted` is a locked, awake session.
    pub(crate) fn sync(&mut self, wanted: bool, now: Instant) {
        self.wanted = wanted;
        for index in self.indexes() {
            let Some((running, startable)) = self
                .slots
                .get(index)
                .filter(|slot| slot.spec.passive)
                .map(|slot| {
                    let startable = slot.unusable.is_none()
                        && slot.state == MethodState::Idle
                        && slot.earliest.is_none_or(|at| at <= now);
                    (slot.run.is_some(), startable)
                })
            else {
                continue;
            };
            match (wanted, running) {
                (false, true) => self.stop(index, now, MethodState::Idle),
                (true, false) if startable => self.start(index, now),
                _ => {}
            }
        }
    }

    /// Activity on a lock window starts the passive methods that paused again.
    pub(crate) fn activity(&mut self) {
        for slot in &mut self.slots {
            if slot.state == MethodState::Paused {
                slot.state = MethodState::Idle;
            }
        }
    }

    /// An answer or a wake-up: methods that couldn't check are tried again.
    pub(crate) fn natural_moment(&mut self) {
        for slot in &mut self.slots {
            if slot.unusable.is_none()
                && matches!(slot.state, MethodState::Paused | MethodState::Unavailable)
            {
                slot.state = MethodState::Idle;
            }
        }
    }

    /// A lock begins or ends: nothing of the one before is kept, and every run ends.
    pub(crate) fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.fresh();
        }
    }

    /// The machine sleeps: a typed check under way is void.
    pub(crate) fn stop_typed(&mut self, now: Instant) {
        for index in self.indexes() {
            if self.slots.get(index).is_some_and(|slot| !slot.spec.passive) {
                self.stop(index, now, MethodState::Idle);
            }
        }
    }

    fn stop_all(&mut self, now: Instant) {
        for index in self.indexes() {
            self.stop(index, now, MethodState::Idle);
        }
    }

    /// Deadlines: an overdue helper is stopped; a passive method pauses, the typed one's check
    /// fails.
    pub(crate) fn tick(&mut self, machine: &mut Machine, now: Instant) {
        for index in self.indexes() {
            let Some(passive) = self
                .slots
                .get(index)
                .filter(|slot| slot.run.as_ref().is_some_and(|run| run.stop_at <= now))
                .map(|slot| slot.spec.passive)
            else {
                continue;
            };
            if passive {
                self.stop(index, now, MethodState::Paused);
            } else {
                self.stop(index, now, MethodState::Idle);
                machine.time_out_attempt(now);
            }
        }
    }

    /// An answer starts the typed method; the helper gets it at its first question. The caller
    /// has the machine's say that the attempt may begin.
    pub(crate) fn begin_typed(&mut self, answer: Secret, now: Instant) {
        let Some(index) = self.slots.iter().position(|slot| !slot.spec.passive) else {
            return;
        };
        self.start(index, now);
        if let Some(slot) = self.slots.get_mut(index) {
            slot.state = MethodState::Idle;
            slot.notices.clear();
            if let Some(run) = &mut slot.run {
                run.pending = Some(answer);
            }
        }
    }

    /// The typed method's answer to the question it waits at, if it waits at one: the answer to
    /// write to the helper `(index, serial)`.
    pub(crate) fn answer_typed(&mut self, answer: Secret) -> Option<(usize, u64, Secret)> {
        let index = self.slots.iter().position(|slot| !slot.spec.passive)?;
        let slot = self.slots.get_mut(index)?;
        let serial = slot.run.as_ref()?.serial;
        slot.prompt.take().map(|_asked| (index, serial, answer))
    }

    /// The method's id.
    pub(crate) fn id(&self, index: usize) -> Option<&str> {
        self.slots.get(index).map(|slot| slot.spec.id.as_str())
    }

    /// A helper started; its standard input is kept for the typed method.
    pub(crate) fn started(&mut self, index: usize, serial: u64, stdin: Option<ChildStdin>) {
        if let Some(run) = self.run_mut(index, serial) {
            run.stdin = stdin;
        }
    }

    fn run_mut(&mut self, index: usize, serial: u64) -> Option<&mut Run> {
        let run = self.slots.get_mut(index)?.run.as_mut()?;
        (run.serial == serial).then_some(run)
    }

    /// One line a helper printed. A question of the typed method returns the answer that waits for
    /// it; otherwise the question is kept for [`Driver::answer_typed`] to answer.
    pub(crate) fn line(&mut self, index: usize, serial: u64, line: &str) -> Option<Secret> {
        self.run_mut(index, serial)?;
        let slot = self.slots.get_mut(index)?;
        if let Some((echo, label)) = helper::parse_prompt_line(line) {
            if slot.spec.passive {
                return None;
            }
            let pending = slot.run.as_mut().and_then(|run| run.pending.take());
            if pending.is_none() {
                slot.prompt = Some(Prompt { label, echo });
            }
            return pending;
        }
        if let Some((kind, text)) = helper::parse_message_line(line) {
            let notice = Notice { kind, text };
            if slot.spec.passive {
                slot.message = Some(notice);
            } else {
                if slot.notices.len() >= MAX_NOTICES {
                    slot.notices.remove(0);
                }
                slot.notices.push(notice);
            }
        }
        None
    }

    /// A helper ended with `code` (`None` for a signal). Acts only for the method's current run.
    /// `true` when it unlocked the session.
    pub(crate) fn ended(
        &mut self,
        index: usize,
        serial: u64,
        code: Option<i32>,
        machine: &mut Machine,
        now: Instant,
    ) -> bool {
        if self.run_mut(index, serial).is_none() {
            return false;
        }
        let end = MethodEnd::from_code(code);
        let backoff = self.timing.backoff;
        let Some(slot) = self.slots.get_mut(index) else {
            return false;
        };
        slot.run = None;
        slot.prompt = None;
        if !slot.spec.passive {
            slot.state = MethodState::Idle;
            let before = machine.state().phase;
            machine.end_attempt(end, now);
            let unlocked =
                before != LockPhase::Unlocking && machine.state().phase == LockPhase::Unlocking;
            if unlocked {
                self.stop_all(now);
            }
            return unlocked;
        }
        let mut unlocked = false;
        match end {
            MethodEnd::Authenticated => {
                unlocked = machine.accept();
                if !unlocked {
                    slot.state = MethodState::Idle;
                }
            }
            MethodEnd::Refused => {
                slot.refusals += 1;
                slot.state = if slot.refusals >= REFUSALS {
                    MethodState::Exhausted
                } else {
                    MethodState::Paused
                };
            }
            MethodEnd::Failed if code.is_none() => {
                // killed from outside: it backs off as a stop does
                slot.earliest = slot.earliest.max(Some(now + backoff));
                slot.state = MethodState::Paused;
            }
            MethodEnd::Unavailable | MethodEnd::Failed => slot.state = MethodState::Unavailable,
        }
        if unlocked {
            self.stop_all(now);
        }
        unlocked
    }
}

type Range = std::ops::Range<usize>;

/// The longest the service waits for a helper to take a line of standard input.
pub(crate) const WRITE_PATIENCE: Duration = Duration::from_secs(1);

/// The line the helper reads for `answer`; wiped when dropped.
pub(crate) fn answer_line(answer: &Secret) -> zeroize::Zeroizing<Vec<u8>> {
    let mut line = zeroize::Zeroizing::new(Vec::with_capacity(answer.expose().len() + 1));
    line.extend_from_slice(answer.expose().as_bytes());
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockFailure;

    fn spec(id: &str, passive: bool) -> MethodSpec {
        MethodSpec {
            id: id.to_owned(),
            label: id.to_owned(),
            passive,
            service: id.to_owned(),
        }
    }

    fn driver(specs: &[MethodSpec]) -> Driver {
        Driver::new(specs, Timing::default(), |_| Ok(()))
    }

    fn locked() -> Machine {
        let mut machine = Machine::default();
        machine.lock();
        machine.compositor(atria_core::ui::LockState::Locked);
        machine
    }

    fn passive() -> Driver {
        driver(&[spec("password", false), spec("fingerprint", true)])
    }

    fn refused(driver: &mut Driver, machine: &mut Machine, now: Instant) {
        driver.sync(true, now);
        let (index, serial, _) = driver.runs().next().unwrap();
        driver.ended(index, serial, Some(1), machine, now);
    }

    #[test]
    fn nothing_runs_or_waits_at_rest() {
        let mut driver = passive();
        assert_eq!(driver.wakeup(), None);
        driver.sync(false, Instant::now());
        assert_eq!(driver.runs().count(), 0);
        assert_eq!(driver.wakeup(), None);
    }

    #[test]
    fn a_passive_method_starts_when_wanted_and_stops_when_not() {
        let mut driver = passive();
        let now = Instant::now();
        driver.sync(true, now);
        let runs: Vec<_> = driver.runs().map(|(_, _, spec)| spec.id.clone()).collect();
        assert_eq!(
            runs,
            ["fingerprint"],
            "the typed method doesn't start by itself"
        );
        assert_eq!(driver.statuses()[0].state, MethodState::Active);
        assert!(driver.wakeup().is_some(), "its deadline");
        driver.sync(false, now);
        assert_eq!(driver.runs().count(), 0);
        assert_eq!(driver.statuses()[0].state, MethodState::Idle);
    }

    #[test]
    fn a_stopped_method_waits_the_backoff_and_activity_starts_a_paused_one() {
        let mut driver = passive();
        let mut machine = locked();
        let start = Instant::now();
        driver.sync(true, start);
        refused(&mut driver, &mut machine, start);
        assert_eq!(driver.statuses()[0].state, MethodState::Paused);
        driver.sync(true, start + Duration::from_secs(10));
        assert_eq!(driver.runs().count(), 0, "paused waits for activity");
        driver.activity();
        driver.sync(true, start + Duration::from_secs(1));
        assert_eq!(driver.runs().count(), 0, "not before the gap");
        assert_eq!(driver.wakeup(), Some(start + Timing::default().gap));
        driver.sync(true, start + Timing::default().gap);
        assert_eq!(driver.runs().count(), 1);
    }

    #[test]
    fn three_refusals_exhaust_a_method_until_the_next_lock() {
        let mut driver = passive();
        let mut machine = locked();
        let mut now = Instant::now();
        for _ in 0..REFUSALS {
            driver.activity();
            now += Duration::from_secs(3);
            refused(&mut driver, &mut machine, now);
        }
        assert_eq!(driver.statuses()[0].state, MethodState::Exhausted);
        driver.activity();
        driver.natural_moment();
        driver.sync(true, now + Duration::from_secs(10));
        assert_eq!(driver.runs().count(), 0);
        driver.reset();
        driver.sync(true, now + Duration::from_secs(10));
        assert_eq!(driver.runs().count(), 1, "a new lock starts over");
    }

    #[test]
    fn a_passive_success_unlocks_once_and_ends_every_run() {
        let mut driver = driver(&[
            spec("password", false),
            spec("fingerprint", true),
            spec("face", true),
        ]);
        let mut machine = locked();
        let now = Instant::now();
        driver.sync(true, now);
        let runs: Vec<_> = driver
            .runs()
            .map(|(index, serial, _)| (index, serial))
            .collect();
        assert_eq!(runs.len(), 2);
        let (first, second) = (runs[0], runs[1]);
        assert!(driver.ended(first.0, first.1, Some(0), &mut machine, now));
        assert_eq!(machine.state().phase, LockPhase::Unlocking);
        assert_eq!(
            driver.runs().count(),
            0,
            "the other method's helper is stopped"
        );
        assert!(
            !driver.ended(second.0, second.1, Some(0), &mut machine, now),
            "its late success is no run's"
        );
    }

    #[test]
    fn a_success_outside_locked_or_for_an_old_run_unlocks_nothing() {
        let mut driver = passive();
        let mut machine = locked();
        let now = Instant::now();
        driver.sync(true, now);
        let (index, serial, _) = driver.runs().next().unwrap();
        machine.sleeping();
        assert!(
            !driver.ended(index, serial, Some(0), &mut machine, now),
            "asleep"
        );
        assert_eq!(machine.state().phase, LockPhase::Locked);

        let mut machine = Machine::default();
        machine.lock();
        let mut driver = passive();
        driver.sync(true, now);
        let (index, serial, _) = driver.runs().next().unwrap();
        assert!(
            !driver.ended(index, serial, Some(0), &mut machine, now),
            "locking"
        );
        assert!(
            !driver.ended(index, serial + 1, Some(0), &mut machine, now),
            "not its serial"
        );
        assert_eq!(machine.state().phase, LockPhase::Locking);
    }

    #[test]
    fn an_end_that_is_no_acceptance_is_never_one() {
        for code in [
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(101),
            Some(-1),
            None,
        ] {
            let mut driver = passive();
            let mut machine = locked();
            let now = Instant::now();
            driver.sync(true, now);
            let (index, serial, _) = driver.runs().next().unwrap();
            assert!(
                !driver.ended(index, serial, code, &mut machine, now),
                "{code:?}"
            );
            assert_eq!(machine.state().phase, LockPhase::Locked, "{code:?}");
        }
    }

    #[test]
    fn a_killed_helper_backs_off_and_pauses_and_an_unavailable_one_waits_for_a_natural_moment() {
        let mut driver = passive();
        let mut machine = locked();
        let now = Instant::now();
        driver.sync(true, now);
        let (index, serial, _) = driver.runs().next().unwrap();
        driver.ended(index, serial, None, &mut machine, now);
        assert_eq!(driver.statuses()[0].state, MethodState::Paused);

        let mut driver = passive();
        driver.sync(true, now);
        let (index, serial, _) = driver.runs().next().unwrap();
        driver.ended(index, serial, Some(3), &mut machine, now);
        assert_eq!(driver.statuses()[0].state, MethodState::Unavailable);
        driver.activity();
        assert_eq!(driver.statuses()[0].state, MethodState::Unavailable);
        driver.natural_moment();
        assert_eq!(driver.statuses()[0].state, MethodState::Idle);
    }

    #[test]
    fn the_typed_method_starts_on_an_answer_and_gets_it_at_its_first_question() {
        let mut driver = passive();
        let now = Instant::now();
        driver.begin_typed(Secret::from("right"), now);
        let (index, serial, spec) = driver.runs().next().unwrap();
        assert_eq!(spec.id, "password");
        assert_eq!(driver.line(index, serial, "info hello"), None);
        assert_eq!(
            driver
                .line(index, serial, "prompt hidden Password: ")
                .map(|secret| secret.expose().to_owned()),
            Some("right".to_owned())
        );
        assert!(
            !driver.awaiting(),
            "the first question is answered by the first answer"
        );
        assert_eq!(driver.line(index, serial, "prompt hidden Code: "), None);
        assert!(driver.awaiting());
        assert_eq!(
            driver.prompt(),
            Prompt {
                label: "Code: ".to_owned(),
                echo: false
            }
        );
        let written = driver.answer_typed(Secret::from("123456"));
        assert_eq!(
            written.map(|(_, _, secret)| secret.expose().to_owned()),
            Some("123456".to_owned())
        );
        assert!(!driver.awaiting());
        assert!(
            driver.answer_typed(Secret::from("again")).is_none(),
            "no question, no answer"
        );
    }

    #[test]
    fn a_typed_deadline_fails_the_check() {
        let mut driver = passive();
        let mut machine = locked();
        let now = Instant::now();
        assert!(machine.begin_attempt(now, false));
        driver.begin_typed(Secret::from("x"), now);
        driver.tick(&mut machine, now + Timing::default().deadline);
        assert_eq!(driver.runs().count(), 0);
        assert_eq!(machine.state().failures, 1);
        assert_eq!(machine.state().failure, Some(LockFailure::TimedOut));
        assert!(!machine.state().checking);
    }

    #[test]
    fn a_passive_deadline_pauses_the_method() {
        let mut driver = passive();
        let mut machine = locked();
        let now = Instant::now();
        driver.sync(true, now);
        driver.tick(&mut machine, now + Timing::default().deadline);
        assert_eq!(driver.statuses()[0].state, MethodState::Paused);
        assert_eq!(machine.state().failures, 0);
    }

    #[test]
    fn notices_of_the_typed_method_are_bounded_and_a_passive_method_keeps_its_last() {
        let mut driver = passive();
        let now = Instant::now();
        driver.begin_typed(Secret::from("x"), now);
        let (index, serial, _) = driver.runs().next().unwrap();
        for number in 0..MAX_NOTICES + 5 {
            driver.line(index, serial, &format!("error line {number}"));
        }
        let notices = driver.notices();
        assert_eq!(notices.len(), MAX_NOTICES);
        assert_eq!(
            notices.last().unwrap().text,
            format!("line {}", MAX_NOTICES + 4)
        );
        assert_eq!(notices.last().unwrap().kind, MessageKind::Error);

        let mut driver = passive();
        driver.sync(true, now);
        let (index, serial, _) = driver.runs().next().unwrap();
        driver.line(index, serial, "info one");
        driver.line(index, serial, "error two");
        assert_eq!(
            driver.statuses()[0]
                .message
                .as_ref()
                .map(|m| m.text.as_str()),
            Some("two")
        );
    }

    #[test]
    fn a_method_whose_service_is_missing_is_unavailable_and_never_starts() {
        let mut driver = Driver::new(
            &[spec("password", false), spec("fingerprint", true)],
            Timing::default(),
            |spec| {
                if spec.id == "password" {
                    Ok(())
                } else {
                    Err("no service".to_owned())
                }
            },
        );
        driver.sync(true, Instant::now());
        driver.natural_moment();
        driver.sync(true, Instant::now());
        assert_eq!(driver.runs().count(), 0);
        assert_eq!(driver.statuses()[0].state, MethodState::Unavailable);
        assert_eq!(
            driver.statuses()[0]
                .message
                .as_ref()
                .map(|n| n.text.as_str()),
            Some("no service")
        );
        assert_eq!(driver.wakeup(), None);
    }
}
