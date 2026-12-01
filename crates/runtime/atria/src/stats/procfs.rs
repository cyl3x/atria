//! The process's numbers from `/proc/self`, for `atria msg stats`. [`process`] is read on
//! request, on the services runtime's blocking pool: the files are the kernel's, but `smaps` takes
//! a moment.

use std::{fs, path::Path, time::Instant};

use atria_ipc::{Gpu, Memory, Process, ThreadCpu};

use crate::heap;

/// The process's numbers now. `started` is when it started.
pub(crate) fn process(started: Instant) -> Process {
    let mut memory = fs::read_to_string("/proc/self/smaps_rollup")
        .map(|text| parse_rollup(&text))
        .unwrap_or_default();
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        let (anon, file) = parse_status_rss(&status);
        memory.rss_anon = anon;
        memory.rss_file = file;
    }
    memory.heap_mapping = fs::read_to_string("/proc/self/smaps")
        .map(|text| parse_heap_mapping(&text))
        .unwrap_or_default();
    memory.gpu = atria_wayland::gpu_memory().map(|gpu| Gpu {
        total: gpu.total,
        resident: gpu.resident,
        purgeable: gpu.purgeable,
    });
    let tasks = tasks(Path::new("/proc/self/task"));
    Process {
        uptime_ms: millis(started.elapsed().as_millis()),
        memory,
        heap: heap::usage().unwrap_or_default(),
        threads: u32::try_from(tasks.threads).unwrap_or(u32::MAX),
        cpu_ms: cpu_ms(),
        voluntary_switches: tasks.voluntary,
        involuntary_switches: tasks.involuntary,
        thread_cpu: tasks.by_name,
    }
}

/// CPU time of the process since start, user and system, threads that ended included, from the
/// kernel's process CPU clock: nanoseconds, where `/proc/self/stat` counts in 10 ms ticks, which at
/// idle shows up as CPU that no service accounts for. The live threads' own `schedstat` would
/// leave out the blocking-pool threads that ended, and their bursts are what a rate needs.
fn cpu_ms() -> u64 {
    let cpu = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    let seconds = u64::try_from(cpu.tv_sec).unwrap_or(0);
    let nanoseconds = u64::try_from(cpu.tv_nsec).unwrap_or(0);
    seconds
        .saturating_mul(1000)
        .saturating_add(nanoseconds / 1_000_000)
}

/// Anonymous resident bytes: `/proc/self/statm`'s resident pages minus its shared ones. Cheap
/// enough to read at every step of a load; 0 where `/proc` can't be read.
pub(crate) fn rss_anon() -> u64 {
    let Ok(statm) = fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    parse_statm_anon(&statm, page_size())
}

fn page_size() -> u64 {
    u64::try_from(rustix::param::page_size()).unwrap_or(4096)
}

fn millis(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// A line `Key:   1234 kB` as bytes.
fn kilobytes(line: &str, key: &str) -> Option<u64> {
    let rest = line.strip_prefix(key)?.strip_prefix(':')?;
    let value: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(value.saturating_mul(1024))
}

fn parse_rollup(text: &str) -> Memory {
    let mut memory = Memory::default();
    for line in text.lines() {
        if let Some(bytes) = kilobytes(line, "Pss") {
            memory.pss = bytes;
        } else if let Some(bytes) = kilobytes(line, "Pss_Anon") {
            memory.pss_anon = bytes;
        } else if let Some(bytes) = kilobytes(line, "Pss_File") {
            memory.pss_file = bytes;
        } else if let Some(bytes) = kilobytes(line, "Rss") {
            memory.rss = bytes;
        }
    }
    memory
}

/// `RssAnon` and `RssFile` of `/proc/self/status`.
fn parse_status_rss(text: &str) -> (u64, u64) {
    let find = |key| {
        text.lines()
            .find_map(|line| kilobytes(line, key))
            .unwrap_or_default()
    };
    (find("RssAnon"), find("RssFile"))
}

/// The resident bytes of the `[heap]` mapping in `smaps`.
fn parse_heap_mapping(text: &str) -> u64 {
    let mut lines = text.lines();
    lines
        .by_ref()
        .find(|line| line.ends_with("[heap]"))
        .and_then(|_| lines.find_map(|line| kilobytes(line, "Rss")))
        .unwrap_or_default()
}

fn parse_statm_anon(text: &str, page: u64) -> u64 {
    let mut fields = text.split_whitespace().skip(1);
    let resident: u64 = fields
        .next()
        .and_then(|field| field.parse().ok())
        .unwrap_or(0);
    let shared: u64 = fields
        .next()
        .and_then(|field| field.parse().ok())
        .unwrap_or(0);
    resident.saturating_sub(shared).saturating_mul(page)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Tasks {
    threads: usize,
    voluntary: u64,
    involuntary: u64,
    by_name: Vec<ThreadCpu>,
}

impl Tasks {
    /// Adds `cpu` of threads called `name` that have ended to their group, which it makes when
    /// none of them is alive.
    fn add_ended(&mut self, name: &str, cpu: std::time::Duration) {
        let cpu_us = u64::try_from(cpu.as_micros()).unwrap_or(u64::MAX);
        if cpu_us == 0 {
            return;
        }
        if let Some(known) = self.by_name.iter_mut().find(|known| known.name == name) {
            known.cpu_us = known.cpu_us.saturating_add(cpu_us);
        } else {
            self.by_name.push(ThreadCpu {
                name: name.to_owned(),
                threads: 0,
                cpu_us,
            });
        }
    }

    fn add_thread(&mut self, name: String, cpu_us: u64) {
        if let Some(known) = self.by_name.iter_mut().find(|known| known.name == name) {
            known.threads += 1;
            known.cpu_us = known.cpu_us.saturating_add(cpu_us);
        } else {
            self.by_name.push(ThreadCpu {
                name,
                threads: 1,
                cpu_us,
            });
        }
    }
}

/// The name the services runtime's blocking threads have in `comm`, which holds 15 bytes.
const BLOCKING: &str = "services-blocki";

/// Adds up the threads in `dir` (`/proc/self/task`): CPU time from `schedstat`, context switches
/// from `status`. A thread that exits while it's read counts as the others. The blocking pool's
/// threads end after a while idle; what the ended ones used counts in their group, so its CPU is
/// since start like the jobs' counters it is compared with.
fn tasks(dir: &Path) -> Tasks {
    let mut total = Tasks::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return total;
    };
    for task in entries.flatten().map(|entry| entry.path()) {
        total.threads += 1;
        if let Ok(text) = fs::read_to_string(task.join("schedstat")) {
            let cpu_ns = parse_schedstat(&text);
            let name = fs::read_to_string(task.join("comm"))
                .map(|name| name.trim_end().to_owned())
                .unwrap_or_default();
            total.add_thread(name, cpu_ns / 1000);
        }
        if let Ok(text) = fs::read_to_string(task.join("status")) {
            let (voluntary, involuntary) = parse_switches(&text);
            total.voluntary = total.voluntary.saturating_add(voluntary);
            total.involuntary = total.involuntary.saturating_add(involuntary);
        }
    }
    total.add_ended(BLOCKING, atria_core::ended_blocking_cpu());
    total
}

/// The time spent on the CPU, nanoseconds: the first field of `schedstat`.
fn parse_schedstat(text: &str) -> u64 {
    text.split_whitespace()
        .next()
        .and_then(|field| field.parse().ok())
        .unwrap_or(0)
}

fn parse_switches(text: &str) -> (u64, u64) {
    let find = |key: &str| {
        text.lines()
            .find_map(|line| {
                line.strip_prefix(key)?
                    .strip_prefix(':')?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0)
    };
    (
        find("voluntary_ctxt_switches"),
        find("nonvoluntary_ctxt_switches"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rollup_splits_pss_and_rss() {
        let memory = parse_rollup(
            "56e1a8a8c000-7ffe5a5f9000 ---p 00000000 00:00 0   [rollup]\n\
             Rss:               81920 kB\n\
             Pss:               60000 kB\n\
             Pss_Dirty:         30000 kB\n\
             Pss_Anon:          25000 kB\n\
             Pss_File:          35000 kB\n\
             Pss_Shmem:             0 kB\n",
        );
        assert_eq!(memory.rss, 81920 * 1024);
        assert_eq!(memory.pss, 60000 * 1024);
        assert_eq!(memory.pss_anon, 25000 * 1024);
        assert_eq!(memory.pss_file, 35000 * 1024);
    }

    #[test]
    fn status_has_the_resident_split() {
        let (anon, file) = parse_status_rss(
            "Name:\tatria\nVmRSS:\t  90000 kB\nRssAnon:\t  40000 kB\nRssFile:\t  50000 kB\nRssShmem:\t 0 kB\n",
        );
        assert_eq!((anon, file), (40000 * 1024, 50000 * 1024));
    }

    #[test]
    fn the_heap_mapping_is_found_by_its_name() {
        let smaps = "\
55d0c8a00000-55d0c8a2b000 r--p 00000000 fd:01 1234  /bin/atria\n\
Size:                172 kB\n\
Rss:                 172 kB\n\
55d0cc4f0000-55d0d0000000 rw-p 00000000 00:00 0     [heap]\n\
Size:              60000 kB\n\
Rss:               33000 kB\n\
Pss:               33000 kB\n\
7f0000000000-7f0000100000 rw-p 00000000 00:00 0\n\
Size:               1024 kB\n\
Rss:                1024 kB\n";
        assert_eq!(parse_heap_mapping(smaps), 33000 * 1024);
        assert_eq!(parse_heap_mapping("no mappings"), 0);
    }

    #[test]
    fn statm_anonymous_is_resident_minus_shared() {
        assert_eq!(
            parse_statm_anon("5000 1000 300 20 0 800 0", 4096),
            700 * 4096
        );
        assert_eq!(parse_statm_anon("", 4096), 0);
    }

    /// Uses `duration` of this thread's CPU time, however loaded the machine is.
    fn burn(duration: std::time::Duration) {
        let used = || {
            let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
            std::time::Duration::new(
                u64::try_from(now.tv_sec).unwrap_or(0),
                u32::try_from(now.tv_nsec).unwrap_or(0),
            )
        };
        let start = used();
        while used().saturating_sub(start) < duration {
            std::hint::black_box(0);
        }
    }

    #[test]
    fn the_cpu_total_keeps_an_ended_thread_and_is_finer_than_a_tick() {
        let before = cpu_ms();
        std::thread::spawn(|| burn(std::time::Duration::from_millis(100)))
            .join()
            .unwrap();
        assert!(
            cpu_ms().saturating_sub(before) >= 90,
            "a thread that ended is still counted"
        );
        let mut readings = Vec::new();
        for _ in 0..20 {
            burn(std::time::Duration::from_millis(1));
            readings.push(cpu_ms());
        }
        assert!(
            readings.iter().any(|ms| ms % 10 != 0),
            "10 ms ticks would only show multiples of 10: {readings:?}"
        );
    }

    #[test]
    fn ended_threads_count_in_their_group() {
        let mut tasks = Tasks::default();
        tasks.add_thread(BLOCKING.into(), 100);
        tasks.add_ended(BLOCKING, std::time::Duration::from_micros(50));
        tasks.add_ended("gone", std::time::Duration::from_micros(7));
        tasks.add_ended("nothing", std::time::Duration::ZERO);
        assert_eq!(
            tasks.by_name,
            [
                ThreadCpu {
                    name: BLOCKING.into(),
                    threads: 1,
                    cpu_us: 150
                },
                ThreadCpu {
                    name: "gone".into(),
                    threads: 0,
                    cpu_us: 7
                }
            ]
        );
    }

    #[test]
    fn schedstat_and_switches_parse() {
        assert_eq!(parse_schedstat("123456789 4000 17\n"), 123_456_789);
        assert_eq!(parse_schedstat(""), 0);
        assert_eq!(
            parse_switches(
                "Name:\tx\nvoluntary_ctxt_switches:\t12\nnonvoluntary_ctxt_switches:\t3\n"
            ),
            (12, 3)
        );
    }

    #[test]
    fn this_process_reads_back() {
        let process = process(Instant::now());
        assert!(process.threads >= 1);
        assert!(process.memory.rss > 0, "{process:?}");
        assert!(process.memory.pss > 0);
        assert!(process.memory.rss_anon > 0);
        assert!(rss_anon() > 0);
        assert_ne!(process.thread_cpu.len(), 0);
    }
}
