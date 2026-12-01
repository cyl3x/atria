//! The busiest and the biggest processes from `/proc/<pid>`, read without spawning `top` or `ps`:
//! every process's CPU time and memory from its `stat`, then the command line and owner of those
//! kept only.
//!
//! # Notes
//!
//! - **Processes** come from `/proc` directly. Each `/proc/<pid>/stat` gives the name (`comm`: the
//!   name may hold `)`, so it ends at the last one), user and system ticks, the start time, and
//!   resident pages. CPU is the time since the last sample, at `clock_ticks_per_second`, as a share
//!   of all online CPUs over the time between the samples, 0 to 1; a process new since then took
//!   all its ticks within it. Every sample reads `/proc/stat` for the number of online CPUs.
//! - **Lists:** by CPU, then memory, then pid; and by memory, then CPU, then pid, from the same
//!   sample, as many each as the sampler was made with. Only the processes kept in either list
//!   have their `cmdline` and `status` read, the latter for the real uid (`own`), once for a
//!   process in both. They appear at the second sample.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;

use crate::state::{Process, ProcessId};

/// The busiest and the biggest processes of one sample.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ranked {
    /// By CPU time since the last sample.
    pub(crate) by_cpu: Vec<Process>,
    /// By resident memory.
    pub(crate) by_memory: Vec<Process>,
}

/// A process as `/proc/<pid>/stat` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stat {
    pub(crate) id: ProcessId,
    /// The kernel's name for it (`comm`).
    pub(crate) name: String,
    /// User and system time, in clock ticks.
    pub(crate) ticks: u64,
    /// Resident memory, in pages.
    pub(crate) pages: u64,
}

/// `/proc/<pid>/stat`: the pid, the name in parentheses, then numbered fields from 3 on. The name
/// may hold spaces and parentheses itself, so it ends at the last `)`. `None` when it doesn't fit.
pub(crate) fn parse_stat(text: &str) -> Option<Stat> {
    let (pid, rest) = text.split_once(" (")?;
    let (name, rest) = rest.rsplit_once(") ")?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // field 3, the state, is the first after the name
    let field = |number: usize| -> Option<u64> { fields.get(number.checked_sub(3)?)?.parse().ok() };
    Some(Stat {
        id: ProcessId {
            pid: pid.trim().parse().ok()?,
            started: field(22)?,
        },
        name: name.to_owned(),
        ticks: field(14)?.saturating_add(field(15)?),
        pages: field(24)?,
    })
}

/// `/proc/<pid>/cmdline`: the arguments, each ended by a NUL, joined by spaces.
pub(crate) fn command_line(bytes: &[u8]) -> String {
    let arguments: Vec<String> = bytes
        .split(|&byte| byte == 0)
        .filter(|argument| !argument.is_empty())
        .map(|argument| String::from_utf8_lossy(argument).into_owned())
        .collect();
    arguments.join(" ")
}

/// The real user id from `/proc/<pid>/status`'s `Uid:` line (real, effective, saved, filesystem).
pub(crate) fn real_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// What a sample leaves for the next: when it was taken, and every process's CPU time then.
#[derive(Debug)]
struct Previous {
    at: Instant,
    ticks: HashMap<ProcessId, u64>,
}

/// Samples the processes while they are read. It moves to a blocking thread for each sample
/// and back.
#[derive(Debug)]
pub(crate) struct Sampler {
    proc: PathBuf,
    top: usize,
    uid: u32,
    clock_ticks: u64,
    page_size: u64,
    previous: Option<Previous>,
}

impl Sampler {
    /// A sampler of the processes in `proc`, keeping the `top` busiest and the `top` biggest,
    /// telling processes of `uid` as the user's own.
    pub(crate) fn new(proc: PathBuf, top: usize, uid: u32) -> Self {
        Self {
            proc,
            top,
            uid,
            clock_ticks: rustix::param::clock_ticks_per_second(),
            page_size: u64::try_from(rustix::param::page_size()).unwrap_or(4096),
            previous: None,
        }
    }

    /// Reads every process, and ranks them by the CPU time they took since the last sample, taken
    /// at `now`, and by memory. `None` for the first sample, which has nothing to compare with.
    ///
    /// Blocks: reads one file per process, and two more for each process kept.
    pub(crate) fn sample(&mut self, now: Instant) -> Option<Ranked> {
        let stats = scan(&self.proc);
        let ticks = stats.iter().map(|stat| (stat.id, stat.ticks)).collect();
        let previous = self.previous.replace(Previous { at: now, ticks })?;
        let elapsed = now.saturating_duration_since(previous.at);
        let cpus = self.cpus();
        let ranked: Vec<(Stat, f64)> = stats
            .into_iter()
            .map(|stat| {
                // a process new since the last sample took all its time within the interval
                let before = previous.ticks.get(&stat.id).copied().unwrap_or_default();
                let cpu = share(
                    stat.ticks.saturating_sub(before),
                    elapsed,
                    self.clock_ticks,
                    cpus,
                );
                (stat, cpu)
            })
            .collect();
        let mut by_cpu: Vec<&(Stat, f64)> = ranked.iter().collect();
        by_cpu.sort_by(|(a, a_cpu), (b, b_cpu)| {
            b_cpu
                .total_cmp(a_cpu)
                .then(b.pages.cmp(&a.pages))
                .then(a.id.pid.cmp(&b.id.pid))
        });
        by_cpu.truncate(self.top);
        let mut by_memory: Vec<&(Stat, f64)> = ranked.iter().collect();
        by_memory.sort_by(|(a, a_cpu), (b, b_cpu)| {
            b.pages
                .cmp(&a.pages)
                .then(b_cpu.total_cmp(a_cpu))
                .then(a.id.pid.cmp(&b.id.pid))
        });
        by_memory.truncate(self.top);
        // a process in both lists is read once
        let mut built: HashMap<ProcessId, Process> = HashMap::new();
        let mut list = |kept: Vec<&(Stat, f64)>| -> Vec<Process> {
            kept.into_iter()
                .map(|(stat, cpu)| {
                    built
                        .entry(stat.id)
                        .or_insert_with(|| self.process(stat.clone(), *cpu))
                        .clone()
                })
                .collect()
        };
        Some(Ranked {
            by_cpu: list(by_cpu),
            by_memory: list(by_memory),
        })
    }

    /// How many CPUs are online, at least 1: what a share of the whole machine is measured against.
    fn cpus(&self) -> usize {
        crate::usage::read(&self.proc.join("stat"))
            .and_then(|text| crate::usage::parse_stat(&text))
            .map_or(1, |times| times.online().max(1))
    }

    /// A ranked process with its command line and owner, which only the kept ones need.
    fn process(&self, stat: Stat, cpu: f64) -> Process {
        let dir = self.proc.join(stat.id.pid.to_string());
        let command = fs::read(dir.join("cmdline"))
            .map(|bytes| command_line(&bytes))
            .unwrap_or_default();
        let owner = fs::read_to_string(dir.join("status"))
            .ok()
            .and_then(|status| real_uid(&status));
        Process {
            id: stat.id,
            name: stat.name,
            command,
            cpu,
            memory: stat.pages.saturating_mul(self.page_size),
            own: owner == Some(self.uid),
        }
    }
}

/// Every process in `proc` whose `stat` reads; one that ends meanwhile is left out.
fn scan(proc: &Path) -> Vec<Stat> {
    let Ok(entries) = fs::read_dir(proc) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = parse_stat(&fs::read_to_string(entry.path().join("stat")).ok()?)?;
            (stat.id.pid == pid).then_some(stat)
        })
        .collect()
}

/// CPU time as a share of `cpus` CPUs: `ticks` of `clock_ticks` per second over `elapsed`.
fn share(ticks: u64, elapsed: Duration, clock_ticks: u64, cpus: usize) -> f64 {
    if elapsed.is_zero() || clock_ticks == 0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "ticks within one interval and the tick rate stay far below 2^52, where f64 is exact"
    )]
    let seconds = ticks as f64 / clock_ticks as f64;
    #[expect(
        clippy::cast_precision_loss,
        reason = "a CPU count stays far below 2^52, where f64 is exact"
    )]
    let capacity = elapsed.as_secs_f64() * cpus.max(1) as f64;
    seconds / capacity
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// A process in `proc` that started at tick `pid * 10`.
    fn process(proc: &Path, pid: u32, ticks: u64, pages: u64, uid: u32, cmdline: &[u8]) {
        let dir = proc.join(pid.to_string());
        fs::create_dir_all(&dir).unwrap();
        let started = u64::from(pid) * 10;
        fs::write(
            dir.join("stat"),
            format!(
                "{pid} (p{pid}) S 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 {started} 0 {pages}\n"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("status"),
            format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        )
        .unwrap();
        fs::write(dir.join("cmdline"), cmdline).unwrap();
    }

    #[test]
    fn processes_are_ranked_by_cpu_time_since_the_last_sample() {
        let proc = TempDir::new().unwrap();
        let hz = rustix::param::clock_ticks_per_second();
        process(proc.path(), 10, 5 * hz, 100, 1000, b"busy-before\0");
        process(proc.path(), 20, 0, 900, 0, b"");
        process(proc.path(), 30, 0, 50, 1000, b"idle\0");
        fs::write(proc.path().join("stat"), "cpu 1 2 3 4\n").unwrap();
        let mut sampler = Sampler::new(proc.path().to_owned(), 3, 1000);
        let start = Instant::now();
        assert_eq!(sampler.sample(start), None);

        process(
            proc.path(),
            10,
            5 * hz + hz / 2,
            100,
            1000,
            b"busy-before\0",
        );
        // new since the first sample, so all its time is the interval's
        process(proc.path(), 40, hz, 10, 0, b"new\0--flag\0");
        // ended since: left out
        fs::remove_dir_all(proc.path().join("30")).unwrap();
        let ranked = sampler.sample(start + Duration::from_secs(2)).unwrap();
        let by_memory: Vec<u32> = ranked
            .by_memory
            .iter()
            .map(|process| process.id.pid)
            .collect();
        // 20 holds the most memory, then 10
        assert_eq!(by_memory, [20, 10, 40]);
        let ranked = ranked.by_cpu;
        let summary: Vec<(u32, f64, bool, &str)> = ranked
            .iter()
            .map(|process| {
                (
                    process.id.pid,
                    process.cpu,
                    process.own,
                    process.command.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (40, 0.5, false, "new --flag"),
                (10, 0.25, true, "busy-before"),
                (20, 0.0, false, ""),
            ]
        );
        assert_eq!(ranked[2].memory, 900 * sampler.page_size);
    }

    #[test]
    fn a_stat_line_reads_its_times_start_and_memory() {
        let line = "4242 (Web Content) S 1 4242 4242 0 -1 4194560 123 0 0 0 1500 250 0 0 20 0 \
                    30 0 987654 3000000000 51200 18446744073709551615 0 0 0 0 0 0 0 4096 0 0 0 \
                    17 3 0 0 0 0 0\n";
        assert_eq!(
            parse_stat(line),
            Some(Stat {
                id: ProcessId {
                    pid: 4242,
                    started: 987_654,
                },
                name: "Web Content".into(),
                ticks: 1750,
                pages: 51_200,
            })
        );
    }

    #[test]
    fn a_name_may_hold_parentheses_and_spaces() {
        let line = "7 (a) b (c)) R 1 7 7 0 -1 0 0 0 0 0 3 4 0 0 20 0 1 0 55 0 9\n";
        let stat = parse_stat(line).unwrap();
        assert_eq!(stat.name, "a) b (c)");
        assert_eq!(stat.ticks, 7);
        assert_eq!(stat.id.started, 55);
        assert_eq!(stat.pages, 9);
    }

    #[test]
    fn a_short_or_broken_stat_is_none() {
        assert_eq!(parse_stat("7 (sh) R 1 7 7"), None);
        assert_eq!(parse_stat("seven (sh) R"), None);
        assert_eq!(parse_stat(""), None);
    }

    #[test]
    fn a_command_line_joins_its_arguments() {
        assert_eq!(
            command_line(b"firefox\0--profile\0/tmp/a b\0"),
            "firefox --profile /tmp/a b"
        );
        assert_eq!(command_line(b"rewritten title"), "rewritten title");
        assert_eq!(command_line(b""), "");
    }

    #[test]
    fn the_real_uid_is_the_first_of_four() {
        let status =
            "Name:\tsleep\nUmask:\t0022\nUid:\t1000\t1001\t1002\t1003\nGid:\t100\t100\t100\t100\n";
        assert_eq!(real_uid(status), Some(1000));
        assert_eq!(real_uid("Name:\tsleep\n"), None);
    }

    #[test]
    fn cpu_time_is_a_share_of_all_cpus() {
        assert_eq!(share(100, Duration::from_secs(1), 100, 1), 1.0);
        assert_eq!(share(100, Duration::from_secs(1), 100, 4), 0.25);
        assert_eq!(share(50, Duration::from_secs(2), 100, 1), 0.25);
        assert_eq!(share(50, Duration::from_secs(2), 100, 0), 0.25);
        assert_eq!(share(50, Duration::ZERO, 100, 1), 0.0);
    }
}
