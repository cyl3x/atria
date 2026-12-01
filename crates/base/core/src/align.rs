//! Periodic work aligned to the wall clock, so what several services and the clock do every few
//! seconds happens in one wakeup of the services thread.
//!
//! A period's ticks are the multiples of it since the Unix epoch: a 1 s timer ticks at every whole
//! second, a 3 s timer when the seconds are a multiple of 3, a minute timer at :00. Timers of
//! different services coincide wherever their multiples do, whenever they were started. The
//! deadline is computed from the wall clock again after every tick, so a timer doesn't drift, and
//! a clock that jumps is caught up with. Waits end at the wall-clock deadline, not only after a
//! monotonic sleep: a suspend that passes a tick ends the wait on the resume, and a clock set
//! (NTP, by hand) ends it so the deadline is computed again (`wall_sleep`). This module owns
//! the timing; what runs on a tick, and the minimum period, are the caller's.

use std::future::pending;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::Instant;

use crate::wall_sleep::wait_wall;

/// How far past its multiple a tick fires, so a clock read at the tick shows the new second or
/// minute. Ticks of one multiple share the moment, and timers of one runtime that expire in the
/// same millisecond are woken together.
const PAST: Duration = Duration::from_millis(5);
/// The shortest period: a shorter one, zero included, would keep a thread busy.
const SHORTEST: Duration = Duration::from_millis(1);

/// A deadline that repeats every multiple of its period on the wall clock.
///
/// It is a plain value: [`wait_for_due`] sleeps until the earliest of several, and
/// [`take_due`](Self::take_due) says which ones are due and moves them on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aligned {
    period: Duration,
    /// The wall-clock multiple (since the epoch) the next tick belongs to; `None` is due at once.
    next: Option<Duration>,
}

impl Aligned {
    /// A timer whose first tick is the next multiple of `period`, which is raised to 1 ms if
    /// shorter.
    pub fn new(period: Duration) -> Self {
        let period = period.max(SHORTEST);
        Self {
            period,
            next: Some(boundary_after(wall(), period)),
        }
    }

    /// A timer that is due at once, and then ticks at the multiples of `period`: for work that
    /// shows a value now and refreshes it with everyone else.
    pub fn immediate(period: Duration) -> Self {
        Self {
            period: period.max(SHORTEST),
            next: None,
        }
    }

    /// The period, after raising it to the shortest.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// Whether the timer is due, and if it is, moves it to the next multiple after now; a missed
    /// tick is skipped, not made up for.
    pub fn take_due(&mut self) -> bool {
        self.take_due_at(wall())
    }

    /// Resolves when the timer ticks and moves it on. Cancel-safe: a dropped future consumes no
    /// tick.
    pub async fn tick(&mut self) {
        wait_for_due([&*self]).await;
        self.take_due();
    }

    fn take_due_at(&mut self, wall: Duration) -> bool {
        let due = self.until_due(wall).is_zero();
        if due {
            self.next = Some(boundary_after(wall.saturating_sub(PAST), self.period));
        }
        due
    }

    fn until_due(&self, wall: Duration) -> Duration {
        match self.next {
            // a deadline more than a period ahead is one the clock went back from: due at once,
            // and taking it realigns the timer to the clock as it reads now
            None => Duration::ZERO,
            Some(next) if next > wall.saturating_add(self.period) => Duration::ZERO,
            Some(next) => next.saturating_add(PAST).saturating_sub(wall),
        }
    }
}

/// Resolves when the earliest of `timers` is due, at once if one is; never without timers. It
/// moves none of them: ask each with [`Aligned::take_due`] afterwards. Cancel-safe.
pub async fn wait_for_due<'a>(timers: impl IntoIterator<Item = &'a Aligned>) {
    wait_for_due_by(wall, wait_wall, timers).await;
}

/// Sleeps until the next multiple of `period`, as [`until_next`] says, and ends at that moment on
/// the wall clock even if the machine was suspended in between. Cancel-safe.
pub async fn sleep_until_next(period: Duration) {
    wait_wall(until_next(period)).await;
}

/// The time until the next multiple of `period` since the epoch, a little past it.
///
/// A clock read then shows the new second or minute. For a sleep that something else may cut
/// short, such as a timer whose period changes.
pub fn until_next(period: Duration) -> Duration {
    until_next_from(wall(), period)
}

fn until_next_from(now: Duration, period: Duration) -> Duration {
    boundary_after(now, period.max(SHORTEST))
        .saturating_add(PAST)
        .saturating_sub(now)
}

async fn wait_for_due_by<'a, Wait: Future<Output = ()>>(
    clock: impl Fn() -> Duration,
    wait_for: impl Fn(Duration) -> Wait,
    timers: impl IntoIterator<Item = &'a Aligned>,
) {
    let timers: Vec<&Aligned> = timers.into_iter().collect();
    loop {
        let now = clock();
        let Some(wait) = timers.iter().map(|timer| timer.until_due(now)).min() else {
            return pending().await;
        };
        if wait.is_zero() {
            return;
        }
        // re-read the clock afterwards: it may have jumped, or the sleep ended early
        wait_for(wait).await;
    }
}

/// The first multiple of `period` after `wall`.
fn boundary_after(wall: Duration, period: Duration) -> Duration {
    let period = period.as_nanos().max(1);
    let next = (wall.as_nanos() / period)
        .saturating_add(1)
        .saturating_mul(period);
    u64::try_from(next).map_or(Duration::MAX, Duration::from_nanos)
}

/// The wall clock since the epoch; zero for a clock set before it. While tokio's time is paused
/// (tests), it moves with that time, so a test's timers don't wait for the real clock.
fn wall() -> Duration {
    let system = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let tokio_now = Instant::now().into_std();
    let std_now = std::time::Instant::now();
    system
        .saturating_add(tokio_now.saturating_duration_since(std_now))
        .saturating_sub(std_now.saturating_duration_since(tokio_now))
}

#[cfg(test)]
mod tests {
    use tokio::time::sleep;

    use super::*;

    const fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// A wall clock that runs with tokio's paused time, starting at `start` seconds.
    fn simulated(start: Duration) -> impl Fn() -> Duration {
        let began = Instant::now();
        move || start + began.elapsed()
    }

    #[test]
    fn a_timer_ticks_at_the_multiples_of_its_period() {
        let mut every_three = Aligned::immediate(secs(3));
        assert!(
            every_three.take_due_at(Duration::from_millis(7_250)),
            "at once"
        );
        assert!(!every_three.take_due_at(Duration::from_millis(8_990)));
        assert!(
            !every_three.take_due_at(secs(9)),
            "not before it is past the multiple"
        );
        assert!(every_three.take_due_at(Duration::from_millis(9_005)));
        assert!(!every_three.take_due_at(Duration::from_millis(9_100)));
        assert_eq!(
            every_three.until_due(Duration::from_millis(9_100)),
            Duration::from_millis(2_905)
        );
    }

    #[test]
    fn a_missed_tick_is_skipped() {
        let mut timer = Aligned::immediate(secs(1));
        assert!(timer.take_due_at(secs(10)));
        assert!(timer.take_due_at(Duration::from_millis(15_500)));
        assert!(!timer.take_due_at(Duration::from_millis(15_900)));
        assert!(timer.take_due_at(Duration::from_millis(16_010)));
    }

    #[test]
    fn a_clock_that_went_back_realigns_and_ticks_again() {
        let mut timer = Aligned::immediate(secs(60));
        assert!(timer.take_due_at(secs(10_000)));
        // an hour back: due at once, then on the multiples of the clock as it reads now
        let back = secs(10_000 - 3_600);
        assert_eq!(timer.until_due(back), Duration::ZERO);
        assert!(timer.take_due_at(back));
        assert!(!timer.take_due_at(back + secs(1)));
        assert_eq!(
            timer.until_due(back + secs(1)),
            secs(60 - 1 - (back.as_secs() % 60)) + PAST
        );
        assert!(timer.take_due_at(secs(6_420) + PAST));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_across_a_clock_set_back_ends_and_the_timer_ticks() {
        let clock = simulated(secs(10_000));
        let mut timer = Aligned::immediate(secs(60));
        assert!(timer.take_due_at(clock()));
        let back = || clock().saturating_sub(secs(3_600));
        let waited = tokio::time::timeout(secs(1), wait_for_due_by(back, sleep, [&timer])).await;
        assert!(
            waited.is_ok(),
            "the wait didn't end after the clock went back"
        );
        assert!(timer.take_due_at(back()));
        wait_for_due_by(back, sleep, [&timer]).await;
        assert!(timer.take_due_at(back()), "the next multiple ticks too");
        assert_eq!(back().as_secs() % 60, 0);
    }

    #[test]
    fn the_period_is_at_least_a_millisecond() {
        assert_eq!(Aligned::new(Duration::ZERO).period(), SHORTEST);
    }

    #[tokio::test(start_paused = true)]
    async fn timers_of_different_periods_coincide_at_common_multiples() {
        let clock = simulated(Duration::from_millis(100_000_500));
        let mut every_two = Aligned::immediate(secs(2));
        let mut every_three = Aligned::immediate(secs(3));
        let mut wakeups = Vec::new();
        for _ in 0..8 {
            wait_for_due_by(&clock, sleep, [&every_two, &every_three]).await;
            let at = clock();
            wakeups.push((
                at.as_secs(),
                every_two.take_due_at(at),
                every_three.take_due_at(at),
            ));
        }
        assert_eq!(
            wakeups,
            [
                (100_000, true, true),
                (100_002, true, true),
                (100_004, true, false),
                (100_005, false, true),
                (100_006, true, false),
                (100_008, true, true),
                (100_010, true, false),
                (100_011, false, true),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn two_timers_started_apart_wake_together() {
        let clock = simulated(Duration::from_millis(40_000_000 + 250));
        let mut first = Aligned::immediate(secs(3));
        assert!(first.take_due_at(clock()));
        sleep(Duration::from_millis(1_200)).await;
        let mut second = Aligned::immediate(secs(3));
        assert!(second.take_due_at(clock()));
        wait_for_due_by(&clock, sleep, [&first, &second]).await;
        let at = clock();
        assert!(first.take_due_at(at));
        assert!(second.take_due_at(at), "one wakeup for both");
        assert_eq!(at.as_secs() % 3, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn no_timer_never_resolves() {
        let clock = simulated(secs(1));
        let waited = tokio::time::timeout(
            secs(3_600),
            wait_for_due_by(&clock, sleep, std::iter::empty::<&Aligned>()),
        )
        .await;
        assert!(waited.is_err());
    }

    #[test]
    fn until_next_lands_just_past_the_multiple() {
        let half_past = secs(1_794_146_730);
        assert_eq!(
            until_next_from(half_past, secs(60)),
            Duration::from_millis(30_005)
        );
        assert_eq!(
            until_next_from(half_past, secs(1)),
            Duration::from_millis(1_005)
        );
        assert!(until_next(secs(60)) <= secs(60) + PAST);
    }

    #[test]
    fn a_deadline_exactly_a_period_ahead_is_waited_for() {
        let timer = Aligned {
            period: secs(3),
            next: Some(secs(12)),
        };
        assert_eq!(timer.until_due(secs(9)), secs(3) + PAST);
        assert_eq!(
            timer.until_due(Duration::from_millis(8_999)),
            Duration::ZERO,
            "further ahead than a period is a clock that went back"
        );
    }

    #[test]
    fn the_wait_until_the_next_multiple_is_within_one_period() {
        let wait = until_next(secs(60));
        assert!(wait > Duration::ZERO && wait <= secs(60) + PAST, "{wait:?}");
    }
}
