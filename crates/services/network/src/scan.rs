//! When to ask NetworkManager for a Wi-Fi scan: at once when access points become demanded, again
//! every 30 s while they stay demanded, and when the user asks; never within 10 s of the last
//! request. Without demand or a request there's no timer.

use std::time::Duration;

use tokio::time::Instant;

/// Scans while access points are demanded, so the list doesn't go stale while it's shown.
const INTERVAL: Duration = Duration::from_secs(30);
/// The least time between two requests: a scan takes a few seconds, and NetworkManager refuses a
/// request while one runs.
const GAP: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub(crate) struct Scans {
    demanded: bool,
    last: Option<Instant>,
    next: Option<Instant>,
}

impl Scans {
    /// Schedules a scan when access points become demanded, and drops the schedule when they no
    /// longer are.
    pub(crate) fn set_demanded(&mut self, demanded: bool, now: Instant) {
        if demanded && !self.demanded {
            self.request(now);
        } else if !demanded {
            self.next = None;
        }
        self.demanded = demanded;
    }

    /// Schedules a scan as soon as the gap since the last one allows.
    pub(crate) fn request(&mut self, now: Instant) {
        let earliest = self.last.map_or(now, |last| (last + GAP).max(now));
        self.next = Some(self.next.map_or(earliest, |next| next.min(earliest)));
    }

    /// When the next scan is due, if one is.
    pub(crate) fn next(&self) -> Option<Instant> {
        self.next
    }

    /// Records a scan requested at `now` and schedules the next one while demanded.
    pub(crate) fn scanned(&mut self, now: Instant) {
        self.last = Some(now);
        self.next = self.demanded.then(|| now + INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_scheduled_without_demand_or_a_request() {
        let mut scans = Scans::default();
        assert_eq!(scans.next(), None);
        scans.set_demanded(false, Instant::now());
        assert_eq!(scans.next(), None);
    }

    #[test]
    fn demand_scans_at_once_then_periodically_until_it_ends() {
        let now = Instant::now();
        let mut scans = Scans::default();
        scans.set_demanded(true, now);
        assert_eq!(scans.next(), Some(now));

        scans.scanned(now);
        assert_eq!(scans.next(), Some(now + INTERVAL));
        // demanded again while demanded changes nothing
        scans.set_demanded(true, now + GAP);
        assert_eq!(scans.next(), Some(now + INTERVAL));

        scans.set_demanded(false, now + GAP);
        assert_eq!(scans.next(), None);
    }

    #[test]
    fn a_request_waits_for_the_gap_since_the_last_scan() {
        let now = Instant::now();
        let mut scans = Scans::default();
        scans.request(now);
        assert_eq!(scans.next(), Some(now));
        scans.scanned(now);
        // without demand nothing follows on its own
        assert_eq!(scans.next(), None);

        scans.request(now + Duration::from_secs(3));
        assert_eq!(scans.next(), Some(now + GAP));
        scans.request(now + Duration::from_secs(25));
        assert_eq!(scans.next(), Some(now + GAP));
    }

    #[test]
    fn a_request_brings_the_periodic_scan_forward() {
        let now = Instant::now();
        let mut scans = Scans::default();
        scans.set_demanded(true, now);
        scans.scanned(now);
        scans.request(now + Duration::from_secs(12));
        assert_eq!(scans.next(), Some(now + Duration::from_secs(12)));
    }

    #[test]
    fn demand_coming_back_soon_after_waits_for_the_gap() {
        let now = Instant::now();
        let mut scans = Scans::default();
        scans.set_demanded(true, now);
        scans.scanned(now);
        scans.set_demanded(false, now + Duration::from_secs(2));
        scans.set_demanded(true, now + Duration::from_secs(4));
        assert_eq!(scans.next(), Some(now + GAP));
    }
}
