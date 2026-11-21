//! Counts a window's frames and the time its render calls took: plain integers updated where the
//! frame is drawn, read only when somebody asks.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

/// Seconds of history behind [`FrameStats::last_minute`].
const SECONDS: u64 = 60;
const WINDOW: usize = 60;

/// What a window's renderer did since the window was created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Frames drawn and presented.
    pub drawn: u64,
    /// The time all render calls took together.
    pub total: Duration,
    /// The longest render call.
    pub longest: Duration,
    /// Frames drawn in the last minute.
    pub last_minute: u32,
    /// When the first frame was committed; `None` before it.
    pub first_frame: Option<Instant>,
    /// `CLOCK_MONOTONIC` nanoseconds of the last frame's commit; `None` before the first.
    pub last_frame_ns: Option<u64>,
    /// `CLOCK_MONOTONIC` nanoseconds of the first frame committed since the window was last shown;
    /// `None` while it is hidden and before its first frame after showing.
    pub shown_frame_ns: Option<u64>,
}

/// The counters of one window. UI thread only.
#[derive(Debug)]
pub(crate) struct FrameCounter {
    created: Instant,
    drawn: Cell<u64>,
    total: Cell<Duration>,
    longest: Cell<Duration>,
    /// Frames per second, a ring indexed by the second since `created` modulo [`WINDOW`].
    per_second: Cell<[u32; WINDOW]>,
    /// The latest second a frame was recorded in.
    latest: Cell<u64>,
}

impl FrameCounter {
    pub(crate) fn new() -> Self {
        Self {
            created: Instant::now(),
            drawn: Cell::new(0),
            total: Cell::new(Duration::ZERO),
            longest: Cell::new(Duration::ZERO),
            per_second: Cell::new([0; WINDOW]),
            latest: Cell::new(0),
        }
    }

    /// Counts a frame whose render call started at `at` and took `took`.
    pub(crate) fn record(&self, at: Instant, took: Duration) {
        self.drawn.set(self.drawn.get().saturating_add(1));
        self.total.set(self.total.get().saturating_add(took));
        self.longest.set(self.longest.get().max(took));
        let latest = self.latest.get();
        let second = self.second(at).max(latest);
        let mut ring = self.per_second.get();
        // the seconds skipped had no frame, and their slots still hold older seconds
        for skipped in latest.saturating_add(1)..=second.min(latest.saturating_add(SECONDS)) {
            if let Some(count) = ring.get_mut(slot(skipped)) {
                *count = 0;
            }
        }
        self.latest.set(second);
        if let Some(count) = ring.get_mut(slot(second)) {
            *count = count.saturating_add(1);
        }
        self.per_second.set(ring);
    }

    /// The counters as of `now`.
    pub(crate) fn stats(&self, now: Instant) -> FrameStats {
        let now = self.second(now);
        let latest = self.latest.get();
        let ring = self.per_second.get();
        let last_minute = (0..SECONDS.min(latest.saturating_add(1)))
            .map(|age| latest - age)
            .filter(|second| second.saturating_add(SECONDS) > now)
            .filter_map(|second| ring.get(slot(second)))
            .sum();
        FrameStats {
            drawn: self.drawn.get(),
            total: self.total.get(),
            longest: self.longest.get(),
            last_minute,
            first_frame: None,
            last_frame_ns: None,
            shown_frame_ns: None,
        }
    }

    fn second(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.created).as_secs()
    }
}

fn slot(second: u64) -> usize {
    usize::try_from(second % SECONDS).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn frames_and_draw_times_add_up() {
        let counter = FrameCounter::new();
        let start = counter.created;
        counter.record(start, 2 * MS);
        counter.record(start + Duration::from_millis(16), 5 * MS);
        counter.record(start + Duration::from_millis(33), 3 * MS);
        let stats = counter.stats(start + Duration::from_millis(40));
        assert_eq!(stats.drawn, 3);
        assert_eq!(stats.total, 10 * MS);
        assert_eq!(stats.longest, 5 * MS);
        assert_eq!(stats.last_minute, 3);
    }

    #[test]
    fn the_last_minute_forgets_older_frames() {
        let counter = FrameCounter::new();
        let start = counter.created;
        let at = |seconds| start + Duration::from_secs(seconds);
        counter.record(at(0), MS);
        counter.record(at(0), MS);
        counter.record(at(10), MS);
        assert_eq!(counter.stats(at(59)).last_minute, 3);
        assert_eq!(counter.stats(at(60)).last_minute, 1);
        counter.record(at(70), MS);
        assert_eq!(counter.stats(at(70)).last_minute, 1);
        assert_eq!(counter.stats(at(129)).last_minute, 1);
        assert_eq!(counter.stats(at(130)).last_minute, 0);
        assert_eq!(counter.stats(at(130)).drawn, 4);
    }

    #[test]
    fn a_quiet_minute_counts_nothing() {
        let counter = FrameCounter::new();
        let start = counter.created;
        counter.record(start, MS);
        assert_eq!(
            counter.stats(start + Duration::from_secs(59)).last_minute,
            1
        );
        assert_eq!(
            counter.stats(start + Duration::from_secs(60)).last_minute,
            0
        );
    }
}
