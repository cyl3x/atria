//! Which test runs next, and what its attempts add up to. No I/O: the pool in `pool.rs` asks it
//! for a job whenever a session is free and tells it how the job went.

use std::collections::VecDeque;

use serde::Serialize;

/// One try of a test.
#[derive(Clone, Debug, Serialize)]
pub struct Attempt {
    pub ok: bool,
    /// A failure on a timing budget, which a busy pool can cause.
    pub budget: bool,
    /// Run with no other test running.
    pub alone: bool,
    pub secs: f64,
    pub session: String,
    /// Why a failed attempt failed: its panic line, or the timeout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The directory a failed attempt's evidence was kept in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// What a test, or one of its runs, came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Passed,
    /// Failed, then passed on the retry: never counted as passed.
    Flaky,
    Failed,
    /// Not (fully) run: the run was stopped first.
    NotRun,
}

/// A run of a test waiting for a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub test: usize,
    pub run: usize,
    pub alone: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Done(Verdict),
    /// Once more in the pool.
    Retry,
    /// Once more with no other test running.
    RetryAlone,
    /// A budget failed under the pool's load: the verdict is the alone run's.
    Alone,
}

fn deferred(attempt: &Attempt) -> bool {
    !attempt.ok && attempt.budget && !attempt.alone
}

fn step(attempts: &[Attempt], retry: bool) -> Option<Step> {
    let last = attempts.last()?;
    let real_failures = attempts
        .iter()
        .filter(|attempt| !attempt.ok && !deferred(attempt))
        .count();
    Some(if last.ok {
        Step::Done(if real_failures > 0 {
            Verdict::Flaky
        } else {
            Verdict::Passed
        })
    } else if deferred(last) {
        Step::Alone
    } else if retry && real_failures == 1 {
        if last.alone {
            Step::RetryAlone
        } else {
            Step::Retry
        }
    } else {
        Step::Done(Verdict::Failed)
    })
}

/// The verdict of one run's attempts.
pub fn run_verdict(attempts: &[Attempt], retry: bool) -> Verdict {
    match step(attempts, retry) {
        Some(Step::Done(verdict)) => verdict,
        _ => Verdict::NotRun,
    }
}

/// The verdict of a test over its runs: the worst of theirs, in the order not run, failed, flaky,
/// passed.
pub fn test_verdict(runs: &[Vec<Attempt>], retry: bool) -> Verdict {
    let verdicts: Vec<Verdict> = runs
        .iter()
        .map(|attempts| run_verdict(attempts, retry))
        .collect();
    [
        Verdict::NotRun,
        Verdict::Failed,
        Verdict::Flaky,
        Verdict::Passed,
    ]
    .into_iter()
    .find(|wanted| verdicts.contains(wanted))
    .unwrap_or(Verdict::NotRun)
}

#[derive(Debug)]
pub struct Scheduler {
    queue: VecDeque<Job>,
    alone: VecDeque<Job>,
    /// `[test][run]` attempts.
    attempts: Vec<Vec<Vec<Attempt>>>,
    retry: bool,
}

impl Scheduler {
    /// `tests` tests of `repeat` runs each. A failure is retried once unless `retry` is off,
    /// which a repeated run turns off: each run counts.
    pub fn new(tests: usize, repeat: usize, retry: bool) -> Self {
        Self {
            queue: VecDeque::new(),
            alone: VecDeque::new(),
            attempts: vec![vec![Vec::new(); repeat]; tests],
            retry,
        }
    }

    /// Queues every run of `tests`, the first run of all of them before the second of any.
    pub fn enqueue(&mut self, tests: &[usize]) {
        let repeat = self.attempts.first().map_or(0, Vec::len);
        for run in 0..repeat {
            for &test in tests {
                self.queue.push_back(Job {
                    test,
                    run,
                    alone: false,
                });
            }
        }
    }

    /// The next job for a free session of the pool.
    pub fn take(&mut self) -> Option<Job> {
        self.queue.pop_front()
    }

    /// The next job that wants the machine to itself.
    pub fn take_alone(&mut self) -> Option<Job> {
        self.alone.pop_front()
    }

    /// Records how `job` went and queues what follows from it.
    pub fn done(&mut self, job: &Job, attempt: Attempt) {
        let Some(attempts) = self
            .attempts
            .get_mut(job.test)
            .and_then(|runs| runs.get_mut(job.run))
        else {
            return;
        };
        attempts.push(attempt);
        match step(attempts, self.retry) {
            Some(Step::Retry) => self.queue.push_front(job.clone()),
            Some(Step::RetryAlone) => self.alone.push_front(job.clone()),
            Some(Step::Alone) => self.alone.push_back(Job {
                alone: true,
                ..job.clone()
            }),
            Some(Step::Done(_)) | None => {}
        }
    }

    pub fn has_alone(&self) -> bool {
        !self.alone.is_empty()
    }

    /// `[test][run]` attempts, in the order they ran.
    pub fn attempts(&self) -> &[Vec<Vec<Attempt>>] {
        &self.attempts
    }

    pub fn retry(&self) -> bool {
        self.retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(ok: bool, budget: bool, alone: bool) -> Attempt {
        Attempt {
            ok,
            budget,
            alone,
            secs: 1.0,
            session: "s".to_owned(),
            note: None,
            evidence: None,
        }
    }

    fn pass() -> Attempt {
        attempt(true, false, false)
    }

    fn fail() -> Attempt {
        attempt(false, false, false)
    }

    fn over_budget() -> Attempt {
        attempt(false, true, false)
    }

    #[test]
    fn a_free_session_takes_the_next_test_in_order() {
        let mut scheduler = Scheduler::new(3, 1, true);
        scheduler.enqueue(&[2, 0, 1]);
        let order: Vec<usize> = std::iter::from_fn(|| scheduler.take())
            .map(|job| job.test)
            .collect();
        assert_eq!(order, [2, 0, 1]);
    }

    #[test]
    fn the_first_run_of_every_test_comes_before_a_second_run() {
        let mut scheduler = Scheduler::new(2, 2, false);
        scheduler.enqueue(&[0, 1]);
        let order: Vec<(usize, usize)> = std::iter::from_fn(|| scheduler.take())
            .map(|job| (job.test, job.run))
            .collect();
        assert_eq!(order, [(0, 0), (1, 0), (0, 1), (1, 1)]);
    }

    #[test]
    fn a_failed_test_is_retried_next_and_passing_the_second_time_is_flaky() {
        let mut scheduler = Scheduler::new(2, 1, true);
        scheduler.enqueue(&[0, 1]);
        let first = scheduler.take().expect("a job");
        scheduler.done(&first, fail());
        assert_eq!(scheduler.take(), Some(first.clone()), "the retry is next");
        scheduler.done(&first, pass());
        assert_eq!(
            run_verdict(&scheduler.attempts()[0][0], true),
            Verdict::Flaky
        );
        assert_eq!(scheduler.take().map(|job| job.test), Some(1));
        assert_eq!(scheduler.take(), None);
    }

    #[test]
    fn a_test_that_fails_twice_failed() {
        let mut scheduler = Scheduler::new(1, 1, true);
        scheduler.enqueue(&[0]);
        let job = scheduler.take().expect("a job");
        scheduler.done(&job, fail());
        let again = scheduler.take().expect("the retry");
        scheduler.done(&again, fail());
        assert_eq!(scheduler.take(), None);
        assert_eq!(
            test_verdict(scheduler.attempts()[0].as_slice(), true),
            Verdict::Failed
        );
    }

    #[test]
    fn a_pass_is_a_pass_and_never_flaky() {
        assert_eq!(run_verdict(&[pass()], true), Verdict::Passed);
    }

    #[test]
    fn a_repeated_run_is_not_retried_so_a_failure_counts() {
        let mut scheduler = Scheduler::new(1, 3, false);
        scheduler.enqueue(&[0]);
        let first = scheduler.take().expect("a job");
        scheduler.done(&first, fail());
        let second = scheduler.take().expect("the next run, not a retry");
        assert_eq!(second.run, 1);
        scheduler.done(&second, pass());
        let third = scheduler.take().expect("the last run");
        scheduler.done(&third, pass());
        assert_eq!(scheduler.take(), None);
        assert_eq!(
            test_verdict(scheduler.attempts()[0].as_slice(), false),
            Verdict::Failed
        );
    }

    #[test]
    fn a_budget_missed_in_the_pool_is_decided_by_a_run_alone() {
        let mut scheduler = Scheduler::new(1, 1, true);
        scheduler.enqueue(&[0]);
        let job = scheduler.take().expect("a job");
        scheduler.done(&job, over_budget());
        assert_eq!(scheduler.take(), None, "not retried in the pool");
        assert!(scheduler.has_alone());
        let alone = scheduler.take_alone().expect("the alone job");
        assert!(alone.alone);
        scheduler.done(&alone, attempt(true, false, true));
        assert_eq!(
            test_verdict(scheduler.attempts()[0].as_slice(), true),
            Verdict::Passed
        );
    }

    #[test]
    fn a_budget_missed_alone_too_is_a_failure_after_one_more_alone_run() {
        let mut scheduler = Scheduler::new(1, 1, true);
        scheduler.enqueue(&[0]);
        let job = scheduler.take().expect("a job");
        scheduler.done(&job, over_budget());
        let alone = scheduler.take_alone().expect("the alone job");
        scheduler.done(&alone, attempt(false, true, true));
        let again = scheduler.take_alone().expect("one retry alone");
        scheduler.done(&again, attempt(false, true, true));
        assert!(!scheduler.has_alone());
        assert_eq!(
            test_verdict(scheduler.attempts()[0].as_slice(), true),
            Verdict::Failed
        );
    }

    #[test]
    fn an_unfinished_run_is_not_a_pass_or_a_failure() {
        assert_eq!(run_verdict(&[], true), Verdict::NotRun);
        assert_eq!(run_verdict(&[fail()], true), Verdict::NotRun);
        assert_eq!(run_verdict(&[over_budget()], true), Verdict::NotRun);
    }

    #[test]
    fn a_test_is_as_bad_as_its_worst_run() {
        let flaky = vec![fail(), pass()];
        assert_eq!(
            test_verdict(&[vec![pass()], flaky.clone()], true),
            Verdict::Flaky
        );
        assert_eq!(
            test_verdict(&[vec![pass()], vec![fail(), fail()], flaky], true),
            Verdict::Failed
        );
    }
}
