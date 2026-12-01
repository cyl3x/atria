//! CPU times from `/proc/stat`, memory from `/proc/meminfo`, and the load from `/proc/loadavg`:
//! parsing them, and CPU usage from two samples. When they're read is the service's.
//!
//! # Notes
//!
//! - **Usage:** CPU from `/proc/stat`, where busy is user, nice, system, irq, softirq, and steal
//!   (guest time is inside user time already) and idle is idle and iowait; usage is the busy share
//!   between two samples, in total and for each CPU online in both, so it appears one interval
//!   after it is first read. Memory from `/proc/meminfo`: `MemTotal`, `MemAvailable` (used is
//!   total minus available), `SwapTotal`, `SwapFree`, and `Cached` (the page cache, part of what's
//!   available), in bytes. The load from `/proc/loadavg`, the uptime from `/proc/uptime`.
//!   `CpuUsage::history` keeps the total of the last 60 samples (`HISTORY`) and `Memory::history`
//!   the used share, oldest first: they build while usage is read and end with the reading, so a
//!   graph is only full once usage has been read for a while. A file that can't be read leaves its
//!   value out.

use std::fs;
use std::path::Path;
use std::time::Duration;

use tracing::debug;

use crate::state::{CpuUsage, LoadAverage, Memory};

/// Time a CPU spent, in clock ticks since boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Times {
    busy: u64,
    idle: u64,
}

/// Every CPU's times at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CpuTimes {
    total: Times,
    /// By CPU number; an offline CPU has no line.
    cores: Vec<(u32, Times)>,
}

impl CpuTimes {
    /// How many CPUs have a line: the ones online.
    pub(crate) fn online(&self) -> usize {
        self.cores.len()
    }
}

/// Reads a file of `/proc`, or `None` with a debug line: these files exist on every kernel the
/// shell runs on, so a failure is odd but not worth more than leaving the value out.
pub(crate) fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .inspect_err(|error| debug!(path = %path.display(), %error, "can't read"))
        .ok()
}

/// The CPU lines of `/proc/stat`: `cpu` for all CPUs, `cpuN` for each, then the ticks spent as
/// user, nice, system, idle, iowait, irq, softirq, steal, guest, and guest nice. Guest time is
/// counted in user time already, so it's left out; waiting for I/O counts as idle. `None` without
/// a `cpu` line.
pub(crate) fn parse_stat(text: &str) -> Option<CpuTimes> {
    let mut total = None;
    let mut cores = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next().and_then(|name| name.strip_prefix("cpu")) else {
            continue;
        };
        let ticks: Vec<u64> = fields
            .take(8)
            .map_while(|field| field.parse().ok())
            .collect();
        let tick = |index: usize| ticks.get(index).copied().unwrap_or_default();
        // older kernels have fewer columns; the first four are always there
        if ticks.len() < 4 {
            continue;
        }
        let times = Times {
            busy: [0, 1, 2, 5, 6, 7]
                .into_iter()
                .fold(0, |sum: u64, index| sum.saturating_add(tick(index))),
            idle: tick(3).saturating_add(tick(4)),
        };
        if name.is_empty() {
            total = Some(times);
        } else if let Ok(number) = name.parse() {
            cores.push((number, times));
        }
    }
    cores.sort_by_key(|&(number, _)| number);
    Some(CpuTimes {
        total: total?,
        cores,
    })
}

/// The share of time busy between two samples, all CPUs and each CPU online in both.
pub(crate) fn usage(earlier: &CpuTimes, later: &CpuTimes) -> CpuUsage {
    CpuUsage {
        total: busy(earlier.total, later.total),
        cores: later
            .cores
            .iter()
            .filter_map(|(number, after)| {
                let (_, before) = earlier.cores.iter().find(|(other, _)| other == number)?;
                Some(busy(*before, *after))
            })
            .collect(),
        history: Vec::new(),
    }
}

/// From 0 to 1; 0 when no time passed. Counters only grow, so one that went back counts as idle.
fn busy(before: Times, after: Times) -> f64 {
    let busy = after.busy.saturating_sub(before.busy);
    let idle = after.idle.saturating_sub(before.idle);
    let all = busy.saturating_add(idle);
    if all == 0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "ticks within one interval stay far below 2^52, where f64 is exact"
    )]
    let share = busy as f64 / all as f64;
    share
}

/// `/proc/meminfo`'s `Key:  value kB` lines, in bytes. `None` without `MemTotal` or
/// `MemAvailable` (since Linux 3.14); missing swap is no swap.
pub(crate) fn parse_meminfo(text: &str) -> Option<Memory> {
    let mut total = None;
    let mut available = None;
    let mut cached = 0;
    let mut swap_total = 0;
    let mut swap_free = 0;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let Some(bytes) = value
            .trim()
            .strip_suffix(" kB")
            .and_then(|kibibytes| kibibytes.trim().parse::<u64>().ok())
            .map(|kibibytes| kibibytes.saturating_mul(1024))
        else {
            continue;
        };
        match key {
            "MemTotal" => total = Some(bytes),
            "MemAvailable" => available = Some(bytes),
            "Cached" => cached = bytes,
            "SwapTotal" => swap_total = bytes,
            "SwapFree" => swap_free = bytes,
            _ => {}
        }
    }
    Some(Memory {
        total: total?,
        available: available?,
        cached,
        swap_total,
        swap_free,
        history: Vec::new(),
    })
}

/// `/proc/uptime`: the seconds since boot, then the idle seconds, which aren't kept.
pub(crate) fn parse_uptime(text: &str) -> Option<Duration> {
    Duration::try_from_secs_f64(text.split_whitespace().next()?.parse().ok()?).ok()
}

/// `/proc/loadavg`: three averages, then tasks and the last pid, which aren't kept.
pub(crate) fn parse_loadavg(text: &str) -> Option<LoadAverage> {
    let mut averages = text.split_whitespace().map(str::parse::<f64>);
    Some(LoadAverage {
        one: averages.next()?.ok()?,
        five: averages.next()?.ok()?,
        fifteen: averages.next()?.ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "\
cpu  1000 50 300 8000 100 20 30 0 200 0
cpu0 600 25 150 3900 60 10 20 0 100 0
cpu1 400 25 150 4100 40 10 10 0 100 0
intr 123456 0 0
ctxt 987654
btime 1700000000
";

    fn times(busy: u64, idle: u64) -> Times {
        Times { busy, idle }
    }

    #[test]
    fn the_cpu_lines_are_read_without_guest_time() {
        assert_eq!(
            parse_stat(STAT),
            Some(CpuTimes {
                total: times(1000 + 50 + 300 + 20 + 30, 8100),
                cores: vec![(0, times(805, 3960)), (1, times(595, 4140))],
            })
        );
    }

    #[test]
    fn short_and_broken_lines_are_skipped_and_no_total_is_none() {
        let old = "cpu 10 0 5 85\ncpu0 1 2\ncpuX 1 2 3 4\n";
        assert_eq!(
            parse_stat(old),
            Some(CpuTimes {
                total: times(15, 85),
                cores: Vec::new(),
            })
        );
        assert_eq!(parse_stat("cpu0 1 2 3 4\n"), None);
        assert_eq!(parse_stat(""), None);
    }

    #[test]
    fn usage_is_the_busy_share_of_the_time_between_samples() {
        let earlier = CpuTimes {
            total: times(100, 300),
            cores: vec![(0, times(50, 150)), (1, times(50, 150)), (2, times(0, 0))],
        };
        let later = CpuTimes {
            total: times(200, 400),
            cores: vec![(0, times(125, 175)), (1, times(75, 225)), (3, times(9, 9))],
        };
        assert_eq!(
            usage(&earlier, &later),
            CpuUsage {
                total: 0.5,
                cores: vec![0.75, 0.25],
                history: Vec::new(),
            }
        );
    }

    #[test]
    fn no_time_or_counters_going_back_is_no_usage() {
        let same = CpuTimes {
            total: times(100, 100),
            cores: Vec::new(),
        };
        assert_eq!(usage(&same, &same).total, 0.0);
        let back = CpuTimes {
            total: times(50, 200),
            cores: Vec::new(),
        };
        assert_eq!(usage(&same, &back).total, 0.0);
    }

    #[test]
    fn memory_is_read_in_bytes() {
        let text = "\
MemTotal:       16308856 kB
MemFree:         1234567 kB
MemAvailable:    8154428 kB
Buffers:          123456 kB
Cached:          4000000 kB
SwapTotal:       8388604 kB
SwapFree:        8388000 kB
HugePages_Total:       0
";
        assert_eq!(
            parse_meminfo(text),
            Some(Memory {
                total: 16_308_856 * 1024,
                available: 8_154_428 * 1024,
                cached: 4_000_000 * 1024,
                swap_total: 8_388_604 * 1024,
                swap_free: 8_388_000 * 1024,
                history: Vec::new(),
            })
        );
    }

    #[test]
    fn memory_needs_its_total_and_available_and_swap_may_be_missing() {
        assert_eq!(
            parse_meminfo("MemTotal: 1000 kB\nMemAvailable: 500 kB\n"),
            Some(Memory {
                total: 1_024_000,
                available: 512_000,
                cached: 0,
                swap_total: 0,
                swap_free: 0,
                history: Vec::new(),
            })
        );
        assert_eq!(parse_meminfo("MemTotal: 1000 kB\nMemFree: 500 kB\n"), None);
    }

    #[test]
    fn uptime_is_the_first_number() {
        assert_eq!(
            parse_uptime("350735.47 234388.90\n"),
            Some(Duration::from_secs_f64(350_735.47))
        );
        assert_eq!(parse_uptime("-1 5"), None);
        assert_eq!(parse_uptime("soon"), None);
        assert_eq!(parse_uptime(""), None);
    }

    #[test]
    fn the_load_average_takes_the_first_three_numbers() {
        assert_eq!(
            parse_loadavg("0.52 1.25 2.00 3/1234 56789\n"),
            Some(LoadAverage {
                one: 0.52,
                five: 1.25,
                fifteen: 2.0,
            })
        );
        assert_eq!(parse_loadavg("0.52 x 2.00"), None);
        assert_eq!(parse_loadavg(""), None);
    }
}
