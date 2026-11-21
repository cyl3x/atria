//! The lock's timing milestones: one `info` line each, read from the journal. They log which
//! trigger began a lock and which method accepted, never a secret and never how close a wrong one
//! was.

use std::time::Instant;

use tracing::info;

use crate::LockPhase;

/// What began a lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// logind's `Lock` signal (`loginctl lock-session`).
    Logind,
    /// logind's `PrepareForSleep`.
    Sleep,
    /// The config's `Lock.lock()` or an IPC call of it.
    Request,
    /// A lock owed from before this shell, locked again.
    Relock,
}

impl Trigger {
    fn name(self) -> &'static str {
        match self {
            Self::Logind => "logind-lock",
            Self::Sleep => "prepare-for-sleep",
            Self::Request => "request",
            Self::Relock => "relock",
        }
    }
}

/// One step of a lock the service logs, with the time since the step it follows.
#[derive(Debug, PartialEq, Eq)]
enum Milestone {
    Began(Trigger),
    Locked {
        elapsed_ms: Option<u128>,
    },
    Drawn {
        elapsed_ms: Option<u128>,
    },
    Accepted {
        by: Option<String>,
        elapsed_ms: Option<u128>,
    },
    Unlocked {
        elapsed_ms: Option<u128>,
    },
}

impl Milestone {
    fn log(&self) {
        match self {
            Self::Began(trigger) => info!(trigger = trigger.name(), "lock began"),
            Self::Locked { elapsed_ms } => info!(elapsed_ms, "lock: the compositor locked"),
            Self::Drawn { elapsed_ms } => info!(elapsed_ms, "lock: every lock window has drawn"),
            Self::Accepted { by, elapsed_ms } => {
                info!(by, elapsed_ms, "unlock: a method accepted");
            }
            Self::Unlocked { elapsed_ms } => info!(elapsed_ms, "unlock: the compositor unlocked"),
        }
    }
}

/// Logs a milestone when the phase or the lock screen moves past it, as one run of the service
/// sees it. Nothing here runs per frame: it is called once per event the service handles.
#[derive(Debug)]
pub(crate) struct Milestones {
    phase: LockPhase,
    presented: bool,
    trigger: Option<Trigger>,
    accepted_by: Option<String>,
    began: Option<Instant>,
    accepted: Option<Instant>,
}

impl Milestones {
    /// Starts at the machine's `phase`, so that a lock from before this run isn't announced again.
    pub(crate) fn new(phase: LockPhase) -> Self {
        Self {
            phase,
            presented: false,
            trigger: None,
            accepted_by: None,
            began: None,
            accepted: None,
        }
    }

    /// What the event being handled would begin a lock as, if it begins one.
    pub(crate) fn trigger(&mut self, trigger: Trigger) {
        self.trigger = Some(trigger);
    }

    /// The method the event being handled would unlock the session with, if it does.
    pub(crate) fn accepted_by(&mut self, method: &str) {
        self.accepted_by = Some(method.to_owned());
    }

    /// Logs the milestones the machine reached since the last call, after an event was handled.
    pub(crate) fn observe(&mut self, now: Instant, phase: LockPhase, presented: bool) {
        for milestone in self.reached(now, phase, presented) {
            milestone.log();
        }
    }

    fn reached(&mut self, now: Instant, phase: LockPhase, presented: bool) -> Vec<Milestone> {
        let mut reached = Vec::new();
        let before = std::mem::replace(&mut self.phase, phase);
        let trigger = self.trigger.take();
        let accepted_by = self.accepted_by.take();
        let elapsed_ms = |since: Option<Instant>| {
            since.map(|since| now.saturating_duration_since(since).as_millis())
        };

        if phase == LockPhase::Locking && before != LockPhase::Locking {
            self.began = Some(now);
            // a lock that follows an unlock only has the sleep to thank for it
            let trigger = if before == LockPhase::Unlocking {
                Trigger::Sleep
            } else {
                trigger.unwrap_or(Trigger::Request)
            };
            reached.push(Milestone::Began(trigger));
        }
        if phase == LockPhase::Locked && before != LockPhase::Locked {
            reached.push(Milestone::Locked {
                elapsed_ms: elapsed_ms(self.began),
            });
        }
        if presented && !self.presented && phase != LockPhase::Unlocked {
            reached.push(Milestone::Drawn {
                elapsed_ms: elapsed_ms(self.began),
            });
        }
        self.presented = presented && phase != LockPhase::Unlocked;
        if phase == LockPhase::Unlocking && before != LockPhase::Unlocking {
            self.accepted = Some(now);
            reached.push(Milestone::Accepted {
                by: accepted_by,
                elapsed_ms: elapsed_ms(self.began),
            });
        }
        if before == LockPhase::Unlocking
            && phase != LockPhase::Unlocking
            && let Some(accepted) = self.accepted.take()
        {
            reached.push(Milestone::Unlocked {
                elapsed_ms: elapsed_ms(Some(accepted)),
            });
        }
        reached
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Steps through a whole lock and unlock, the method `by` unlocking it, after `trigger` began
    /// it.
    fn cycle(trigger: Trigger, by: &str) -> Vec<Milestone> {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut milestones = Milestones::new(LockPhase::Unlocked);
        milestones.trigger(trigger);
        let mut reached = milestones.reached(at(0), LockPhase::Locking, false);
        reached.extend(milestones.reached(at(40), LockPhase::Locked, false));
        reached.extend(milestones.reached(at(90), LockPhase::Locked, true));
        // reports of the same state add nothing
        reached.extend(milestones.reached(at(95), LockPhase::Locked, true));
        milestones.accepted_by(by);
        reached.extend(milestones.reached(at(5_000), LockPhase::Unlocking, true));
        reached.extend(milestones.reached(at(5_030), LockPhase::Unlocked, false));
        reached
    }

    #[test]
    fn every_milestone_of_a_lock_is_one_step_with_its_time() {
        assert_eq!(
            cycle(Trigger::Logind, "password"),
            [
                Milestone::Began(Trigger::Logind),
                Milestone::Locked {
                    elapsed_ms: Some(40)
                },
                Milestone::Drawn {
                    elapsed_ms: Some(90)
                },
                Milestone::Accepted {
                    by: Some("password".to_owned()),
                    elapsed_ms: Some(5000)
                },
                Milestone::Unlocked {
                    elapsed_ms: Some(30)
                },
            ]
        );

        let fingerprint = cycle(Trigger::Sleep, "fingerprint");
        assert_eq!(fingerprint.first(), Some(&Milestone::Began(Trigger::Sleep)));
        assert!(fingerprint.iter().any(|step| matches!(
            step,
            Milestone::Accepted { by: Some(by), .. } if by == "fingerprint"
        )));

        for trigger in [Trigger::Request, Trigger::Relock] {
            assert_eq!(
                cycle(trigger, "password").first(),
                Some(&Milestone::Began(trigger))
            );
        }
    }

    #[test]
    fn a_lock_that_follows_an_unlock_is_the_sleeps_and_a_lock_from_before_a_run_is_not_announced() {
        let start = Instant::now();
        let mut milestones = Milestones::new(LockPhase::Locked);
        assert_eq!(
            milestones.reached(start, LockPhase::Locked, false),
            [],
            "nothing at rest"
        );

        milestones.reached(start, LockPhase::Unlocking, false);
        let reached = milestones.reached(start, LockPhase::Locking, false);
        assert!(
            reached.contains(&Milestone::Began(Trigger::Sleep)),
            "{reached:?}"
        );
    }
}
