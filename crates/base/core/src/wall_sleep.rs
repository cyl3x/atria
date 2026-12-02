//! A wait for a wall-clock deadline that a suspend doesn't stretch.
//!
//! tokio's timers run on `CLOCK_MONOTONIC`, which stands still while the machine sleeps: a sleep
//! that was 40 s from its deadline at suspend is still 40 s long after the resume. The wait here
//! also holds a `CLOCK_REALTIME` timerfd armed with an absolute deadline, which expires at once
//! on a resume that passed it, and with `TFD_TIMER_CANCEL_ON_SET`, which the kernel cancels when
//! the clock is set (an NTP step, a manual change), so the wait ends and the caller re-reads the
//! clock. A change of time zone sets no clock; the next tick shows it.
//!
//! The monotonic sleep stays as the wait's upper bound: it is the whole wait if no timerfd can
//! be had, and it is what moves under tokio's paused time in tests. On the services thread,
//! whose runtime is never paused, an armed timerfd is the whole wait: the sleep would wake the
//! thread early, as tokio's timer wheel parks only until the start of the slot that holds a timer.

use std::cell::Cell;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fd::OwnedFd;
use rustix::time::{
    Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
    timerfd_settime,
};
use tokio::io::unix::AsyncFd;
use tokio::time::sleep;

thread_local! {
    static RUNTIME_NEVER_PAUSED: Cell<bool> = const { Cell::new(false) };
}

/// Marks the calling thread's runtime as one whose time is never paused.
pub(crate) fn mark_runtime_never_paused() {
    RUNTIME_NEVER_PAUSED.set(true);
}

const CLOCK: TimerfdClockId = TimerfdClockId::Realtime;
const CREATE: TimerfdFlags = TimerfdFlags::NONBLOCK.union(TimerfdFlags::CLOEXEC);
const ARM: TimerfdTimerFlags = TimerfdTimerFlags::ABSTIME.union(TimerfdTimerFlags::CANCEL_ON_SET);

/// Waits `wait` from now, or until the wall clock reaches that moment if it does so first: a
/// resume, or a clock set. Cancel-safe: the timerfd is closed when the future is dropped.
pub(crate) async fn wait_wall(wait: Duration) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    wait_until(now.saturating_add(wait), wait).await;
}

/// Waits until the wall clock reads `deadline` since the epoch, but at most `monotonic`.
async fn wait_until(deadline: Duration, monotonic: Duration) {
    match armed(deadline) {
        Ok(timer) if RUNTIME_NEVER_PAUSED.get() => {
            // readable, or an error: the deadline passed or the clock was set
            drop(timer.readable().await);
        }
        Ok(timer) => {
            tokio::select! {
                () = sleep(monotonic) => {}
                // readable, or an error: the deadline passed or the clock was set
                _ = timer.readable() => {}
            }
        }
        Err(error) => {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(%error, "no wall-clock timer; timed work may run late after a resume");
            }
            sleep(monotonic).await;
        }
    }
}

fn armed(deadline: Duration) -> io::Result<AsyncFd<OwnedFd>> {
    let timer = timerfd_create(CLOCK, CREATE)?;
    timerfd_settime(&timer, ARM, &expiry(deadline))?;
    // the replacement, `AsyncFd::register`, is `unsafe`; `new` is sound here because the
    // `OwnedFd` is closed only when the `AsyncFd` drops it
    #[expect(
        deprecated,
        reason = "AsyncFd::register is unsafe; an OwnedFd is I/O safe"
    )]
    let timer = AsyncFd::new(timer)?;
    Ok(timer)
}

/// A one-shot expiry at `deadline` since the epoch. An all-zero value would disarm the timer.
fn expiry(deadline: Duration) -> Itimerspec {
    let nanos = deadline.subsec_nanos();
    let mut value = Timespec {
        tv_sec: i64::try_from(deadline.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(nanos),
    };
    if value.tv_sec == 0 && value.tv_nsec == 0 {
        value.tv_nsec = 1;
    }
    Itimerspec {
        it_interval: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: value,
    }
}

#[cfg(test)]
mod tests {
    use rustix::time::timerfd_gettime;
    use tokio::time::timeout;

    use super::*;

    fn now() -> Duration {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap()
    }

    #[test]
    fn the_timer_is_a_realtime_timer_armed_absolute_and_cancelled_by_a_clock_set() {
        assert_eq!(CLOCK, TimerfdClockId::Realtime);
        assert_eq!(
            ARM,
            TimerfdTimerFlags::ABSTIME | TimerfdTimerFlags::CANCEL_ON_SET
        );
        assert_eq!(CREATE, TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC);

        let value = expiry(Duration::new(1_794_146_730, 5_000_000)).it_value;
        assert_eq!((value.tv_sec, value.tv_nsec), (1_794_146_730, 5_000_000));
        let epoch = expiry(Duration::ZERO).it_value;
        assert_ne!((epoch.tv_sec, epoch.tv_nsec), (0, 0), "zero would disarm");
    }

    #[test]
    fn the_armed_timer_counts_down_to_the_wall_clock_deadline() {
        let deadline = now() + Duration::from_secs(60);
        let timer = timerfd_create(CLOCK, CREATE).unwrap();
        timerfd_settime(&timer, ARM, &expiry(deadline)).unwrap();
        let left = timerfd_gettime(&timer).unwrap().it_value;
        let left = Duration::new(
            left.tv_sec.try_into().unwrap(),
            left.tv_nsec.try_into().unwrap(),
        );
        assert!(
            left > Duration::from_secs(58) && left <= Duration::from_secs(60),
            "{left:?}"
        );
    }

    #[tokio::test]
    async fn the_wall_clock_deadline_ends_a_longer_monotonic_wait() {
        // a suspend leaves the monotonic remainder longer than the wall clock's
        let deadline = now() + Duration::from_millis(100);
        let began = std::time::Instant::now();
        timeout(
            Duration::from_secs(5),
            wait_until(deadline, Duration::from_secs(3_600)),
        )
        .await
        .unwrap();
        assert!(now() >= deadline, "not before the deadline");
        assert!(
            began.elapsed() < Duration::from_millis(600),
            "{:?}",
            began.elapsed()
        );
    }

    #[tokio::test]
    async fn a_deadline_in_the_past_resolves_at_once() {
        let deadline = now().saturating_sub(Duration::from_secs(10));
        timeout(
            Duration::from_millis(200),
            wait_until(deadline, Duration::from_secs(3_600)),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_monotonic_wait_still_bounds_it() {
        let far = now() + Duration::from_secs(3_600);
        timeout(
            Duration::from_secs(5),
            wait_until(far, Duration::from_millis(50)),
        )
        .await
        .unwrap();
    }
}
