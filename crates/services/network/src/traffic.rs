//! Traffic rates per interface from the kernel's counters in `/proc/net/dev`: the service samples
//! them at every whole second of the wall clock while a binding asks for a device's traffic, and
//! not at all otherwise.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use tokio::time::Instant;
use tracing::debug;

use crate::state::{InterfaceName, Rates};

/// How often the counters are sampled while traffic is asked.
pub(crate) const PERIOD: Duration = Duration::from_secs(1);

/// An interface's byte counters since it appeared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counters {
    rx: u64,
    tx: u64,
}

/// Every interface's counters at one moment.
#[derive(Debug)]
struct Sample {
    at: Instant,
    counters: BTreeMap<String, Counters>,
}

/// The counters' last sample and the rates since the one before.
#[derive(Debug)]
pub(crate) struct Meter {
    source: PathBuf,
    last: Option<Sample>,
    rates: Vec<Rates>,
}

impl Meter {
    /// A meter reading `source`, `/proc/net/dev` or a test's file. It reads nothing until sampled.
    pub(crate) fn new(source: PathBuf) -> Self {
        Self {
            source,
            last: None,
            rates: Vec::new(),
        }
    }

    /// Reads the counters and computes the rates since the last sample.
    ///
    /// `/proc/net/dev` is generated from the kernel's counters in memory, so it's read in place
    /// rather than on a blocking thread. A file that can't be read is logged and keeps the last
    /// rates.
    pub(crate) fn sample(&mut self) {
        let text = match fs::read_to_string(&self.source) {
            Ok(text) => text,
            Err(error) => {
                debug!(path = %self.source.display(), %error, "can't read the traffic counters");
                return;
            }
        };
        let sample = Sample {
            at: Instant::now(),
            counters: parse(&text),
        };
        if let Some(last) = &self.last {
            self.rates = rates(last, &sample);
        }
        self.last = Some(sample);
    }

    /// Forgets the last sample and the rates, once nothing asks: a sample taken again later
    /// starts afresh, rather than averaging over the time nobody asked.
    pub(crate) fn reset(&mut self) {
        self.last = None;
        self.rates.clear();
    }

    /// The rates of every interface the last two samples have in common.
    pub(crate) fn rates(&self) -> &[Rates] {
        &self.rates
    }
}

/// The counters of every interface in the text of `/proc/net/dev`: two header lines, then one line
/// per interface, `name: ` and 16 numbers, the received bytes first and the sent bytes ninth. A
/// line that doesn't fit is skipped.
pub(crate) fn parse(text: &str) -> BTreeMap<String, Counters> {
    let mut counters = BTreeMap::new();
    for line in text.lines() {
        // interface names can't contain a colon; wide counters may follow it without a space
        let Some((name, numbers)) = line.split_once(':') else {
            continue;
        };
        let mut numbers = numbers.split_whitespace().map(str::parse::<u64>);
        let rx = numbers.next();
        let tx = numbers.nth(7);
        if let (Some(Ok(rx)), Some(Ok(tx))) = (rx, tx) {
            counters.insert(name.trim().to_owned(), Counters { rx, tx });
        }
    }
    counters
}

/// Bytes per second between two samples, for the interfaces both have. A counter that went
/// backwards belongs to an interface that was created again: it counts as no traffic.
fn rates(earlier: &Sample, later: &Sample) -> Vec<Rates> {
    let elapsed = later.at.saturating_duration_since(earlier.at).as_micros();
    if elapsed == 0 {
        return Vec::new();
    }
    let per_second = |before: u64, after: u64| {
        let bytes = u128::from(after.saturating_sub(before));
        u64::try_from(bytes.saturating_mul(1_000_000) / elapsed).unwrap_or(u64::MAX)
    };
    later
        .counters
        .iter()
        .filter_map(|(name, after)| {
            let before = earlier.counters.get(name)?;
            Some(Rates {
                interface: InterfaceName(name.clone()),
                rx_bytes_per_second: per_second(before.rx, after.rx),
                tx_bytes_per_second: per_second(before.tx, after.tx),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROC_NET_DEV: &str = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:  123456     100    0    0    0     0          0         0   123456     100    0    0    0     0       0          0
wlp2s0: 98765432 70000    0    0    0     0          0         0 12345678   40000    0    0    0     0       0          0
enp3s0:18446744073709551615 1 0 0 0 0 0 0 7 1 0 0 0 0 0 0
";

    fn sample(at: Instant, counters: &[(&str, u64, u64)]) -> Sample {
        Sample {
            at,
            counters: counters
                .iter()
                .map(|&(name, rx, tx)| (name.to_owned(), Counters { rx, tx }))
                .collect(),
        }
    }

    fn traffic(interface: &str, rx: u64, tx: u64) -> Rates {
        Rates {
            interface: InterfaceName(interface.into()),
            rx_bytes_per_second: rx,
            tx_bytes_per_second: tx,
        }
    }

    #[test]
    fn every_interface_line_is_read_and_the_headers_are_skipped() {
        let counters = parse(PROC_NET_DEV);
        assert_eq!(
            counters.into_iter().collect::<Vec<_>>(),
            [
                (
                    "enp3s0".to_owned(),
                    Counters {
                        rx: u64::MAX,
                        tx: 7
                    }
                ),
                (
                    "lo".to_owned(),
                    Counters {
                        rx: 123_456,
                        tx: 123_456
                    }
                ),
                (
                    "wlp2s0".to_owned(),
                    Counters {
                        rx: 98_765_432,
                        tx: 12_345_678
                    }
                ),
            ]
        );
    }

    #[test]
    fn lines_that_dont_fit_are_skipped() {
        let counters =
            parse("short: 1 2 3\nnot numbers: a b c d e f g h i j\nok: 1 0 0 0 0 0 0 0 2\n");
        assert_eq!(
            counters.into_iter().collect::<Vec<_>>(),
            [("ok".to_owned(), Counters { rx: 1, tx: 2 })]
        );
        assert!(parse("").is_empty());
    }

    #[test]
    fn rates_are_bytes_per_second_over_the_time_between_samples() {
        let start = Instant::now();
        let earlier = sample(start, &[("wlan0", 1_000, 500), ("eth0", 0, 0)]);
        let later = sample(
            start + Duration::from_millis(500),
            &[("wlan0", 3_000, 600), ("eth0", 0, 0)],
        );
        assert_eq!(
            rates(&earlier, &later),
            [traffic("eth0", 0, 0), traffic("wlan0", 4_000, 200)]
        );
    }

    #[test]
    fn a_counter_that_went_back_is_no_traffic_and_a_new_interface_waits_for_its_second_sample() {
        let start = Instant::now();
        let earlier = sample(start, &[("wg0", 9_000, 9_000)]);
        let later = sample(
            start + Duration::from_secs(1),
            &[("wg0", 100, 9_100), ("tun0", 5, 5)],
        );
        assert_eq!(rates(&earlier, &later), [traffic("wg0", 0, 100)]);
    }

    #[test]
    fn samples_at_the_same_moment_have_no_rates() {
        let start = Instant::now();
        let earlier = sample(start, &[("wlan0", 0, 0)]);
        let later = sample(start, &[("wlan0", 10, 10)]);
        assert_eq!(rates(&earlier, &later), []);
    }

    #[test]
    fn huge_counters_dont_overflow() {
        let start = Instant::now();
        let earlier = sample(start, &[("eth0", 0, 0)]);
        let later = sample(start + Duration::from_micros(1), &[("eth0", u64::MAX, 0)]);
        assert_eq!(rates(&earlier, &later), [traffic("eth0", u64::MAX, 0)]);
    }
}
