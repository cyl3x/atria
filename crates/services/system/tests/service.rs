//! The system service on the actor runtime, against fixture trees of `/proc` and `/sys`: what it
//! reads on demand and when, that it keeps no timer once nothing is demanded, and ending
//! processes. Signals go only to `sleep` processes the tests spawn; the real `/proc` is only read,
//! for those processes' entries.
//!
//! Paused time, except for the signal tests, which wait for real processes, and the slow sensor's.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use atria_core::actor::{Demand, DemandOf, SnapshotOf};
use atria_core::definition::{AnyQuery, AttemptValue, Wants};
use atria_core::until_next;
use atria_system::{
    Backends, CpuUsage, LoadAverage, Memory, Process, ProcessId, Sensors, Signal, SignalKind,
    System, SystemFailureReason, SystemSensor, SystemState, SystemView,
};
use atria_test_support::{PATIENCE, until};
use inotify::{Inotify, WatchMask};
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio::time::{Instant, timeout};

const A_DAY: Duration = Duration::from_hours(24);

/// A `/proc` and `/sys` of the test's own.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    /// Two CPUs, 16 GiB with half available, some swap, a CPU package sensor and a drive's, a
    /// suspended GPU's, and two processes.
    fn new() -> Self {
        let fixture = Self {
            dir: TempDir::new().unwrap(),
        };
        fixture.cpu(&[(100, 100, 800), (50, 50, 400), (50, 50, 400)]);
        fixture.write(
            "proc/meminfo",
            "MemTotal:       16777216 kB\nMemFree:  1000 kB\nMemAvailable:    8388608 kB\n\
             Cached:          2097152 kB\nSwapTotal:       4194304 kB\nSwapFree:        4194304 kB\n",
        );
        fixture.write("proc/uptime", "3725.50 7000.00\n");
        fixture.write("proc/loadavg", "0.50 0.75 1.00 2/345 6789\n");
        fixture.write("sys/class/hwmon/hwmon0/name", "nvme\n");
        fixture.write("sys/class/hwmon/hwmon0/temp1_input", "38850\n");
        fixture.write("sys/class/hwmon/hwmon0/temp1_label", "Composite\n");
        fixture.write("sys/class/hwmon/hwmon1/name", "coretemp\n");
        fixture.write("sys/class/hwmon/hwmon1/temp1_input", "55000\n");
        fixture.write("sys/class/hwmon/hwmon1/temp1_label", "Package id 0\n");
        fixture.write("sys/class/hwmon/hwmon2/name", "amdgpu\n");
        fixture.write("sys/class/hwmon/hwmon2/temp1_input", "60000\n");
        fixture.write(
            "sys/class/hwmon/hwmon2/device/power/runtime_status",
            "suspended\n",
        );
        fixture.process(
            100,
            "firefox",
            1000,
            50_000,
            uid(),
            b"firefox\0--new-window\0",
        );
        fixture.process(300, "kworker/0:1", 10, 0, 0, b"");
        fixture
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn backends(&self) -> Backends {
        Backends {
            proc: self.path("proc"),
            sys: self.path("sys"),
            os_release: self.path("etc/os-release"),
        }
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// `/proc/stat` with these busy (user, system) and idle ticks, all CPUs first.
    fn cpu(&self, cpus: &[(u64, u64, u64)]) {
        let mut text = String::new();
        for (index, (user, system, idle)) in cpus.iter().enumerate() {
            let name = index
                .checked_sub(1)
                .map_or_else(|| "cpu ".to_owned(), |number| format!("cpu{number}"));
            writeln!(text, "{name} {user} 0 {system} {idle} 0 0 0 0 0 0").unwrap();
        }
        text.push_str("ctxt 12345\nbtime 1700000000\n");
        self.write("proc/stat", &text);
    }

    /// A process that started at tick `pid * 10`, with `ticks` of CPU time and `pages` resident.
    fn process(&self, pid: u32, name: &str, ticks: u64, pages: u64, uid: u32, cmdline: &[u8]) {
        let started = u64::from(pid) * 10;
        self.write(
            &format!("proc/{pid}/stat"),
            &format!(
                "{pid} ({name}) S 1 {pid} {pid} 0 -1 4194304 0 0 0 0 {ticks} 0 0 0 20 0 1 0 \
                 {started} 0 {pages} 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0\n"
            ),
        );
        self.write(
            &format!("proc/{pid}/status"),
            &format!("Name:\t{name}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
        );
        let cmdline_path = self.path(&format!("proc/{pid}/cmdline"));
        fs::write(cmdline_path, cmdline).unwrap();
    }
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// Root owns every process, so another user's process, which these tests need, can't exist.
fn as_root(test: &str) -> bool {
    let root = uid() == 0;
    if root {
        eprintln!("{test} skipped: every process is root's own");
    }
    root
}

fn ticks(seconds: f64) -> u64 {
    let per_second = rustix::param::clock_ticks_per_second();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "a few seconds' worth of ticks, a small whole number"
    )]
    let ticks = (seconds * per_second as f64).round() as u64;
    ticks
}

fn page_size() -> u64 {
    u64::try_from(rustix::param::page_size()).unwrap()
}

type Running = atria_test_support::Running<System>;

/// The demand of windows that read usage at `usage`, the process lists at `processes`, and call
/// `System.sensors` with each of `selectors`.
fn reading(
    usage: Option<Duration>,
    processes: Option<Duration>,
    selectors: &[&str],
) -> DemandOf<System> {
    let mut wants = Wants::default();
    if let Some(rate) = usage {
        wants = wants.read(SystemView::CPU, Some(rate));
        wants = wants.read(SystemView::MEMORY, Some(rate));
        wants = wants.read(SystemView::LOAD, Some(rate));
        wants = wants.read(SystemView::UPTIME, Some(rate));
    }
    if let Some(rate) = processes {
        wants = wants.read(SystemView::PROCESSES, Some(rate));
        wants = wants.read(SystemView::PROCESSES_BY_MEMORY, Some(rate));
    }
    Demand {
        wants,
        queries: selectors
            .iter()
            .map(|selector| AnyQuery::new(sensors(selector)))
            .collect(),
    }
}

fn sensors(selector: &str) -> Sensors {
    Sensors {
        selector: selector.into(),
    }
}

/// The rows `System.sensors(selector)` answers: `None` while pending, else the rows' device and
/// value.
fn rows(snapshot: &SnapshotOf<System>, selector: &str) -> Option<Vec<(String, f64)>> {
    snapshot.answer_of(&sensors(selector)).map(|rows| {
        rows.iter()
            .map(|row: &SystemSensor| (row.device.clone(), row.value))
            .collect()
    })
}

fn start(backends: Backends) -> Running {
    Running::start(backends)
}

/// Runs `test` on a `LocalSet`, where actors run.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

/// Waits until just past a multiple of `period` on the wall clock, where the timers tick, so that
/// what is demanded now is next read exactly one `period` later.
async fn align(period: Duration) {
    tokio::time::sleep(until_next(period)).await;
}

/// Waits until a blocking read has closed `count` of the watched files. The clock stands still
/// meanwhile: a read on the blocking pool keeps paused time from moving.
async fn read_once(inotify: &mut Inotify, count: usize) {
    let mut closed = 0;
    let mut buffer = [0; 1024];
    while closed < count {
        match inotify.read_events(&mut buffer) {
            Ok(events) => closed += events.count(),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                tokio::task::yield_now().await;
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// A wall-aligned tick lands within the timer's resolution of its period.
fn assert_tick(elapsed: Duration, period: Duration) {
    assert!(
        (period..period + Duration::from_millis(2)).contains(&elapsed),
        "{elapsed:?} isn't a tick of {period:?}"
    );
}

fn watch(fixture: &Fixture, relative: &str, mask: WatchMask) -> Inotify {
    let inotify = Inotify::init().unwrap();
    inotify.watches().add(fixture.path(relative), mask).unwrap();
    inotify
}

fn unread(inotify: &mut Inotify) -> bool {
    matches!(
        inotify.read_events(&mut [0; 1024]),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock
    )
}

#[tokio::test(start_paused = true)]
async fn the_os_and_the_processor_are_named_when_the_service_starts() {
    local!(async {
        let fixture = Fixture::new();
        fixture.write(
            "etc/os-release",
            "NAME=\"Testix\"\nPRETTY_NAME=\"Testix 1 (Sample)\"\n",
        );
        fixture.write(
            "proc/cpuinfo",
            "processor\t: 0\nmodel name\t: Sample CPU @ 3 GHz\n",
        );
        let mut running = start(fixture.backends());
        running.until_available().await;
        let snapshot = running.snapshot.borrow().clone();
        assert_eq!(snapshot.os_name, "Testix 1 (Sample)");
        assert_eq!(snapshot.cpu_model, "Sample CPU @ 3 GHz");
    });
}

#[tokio::test(start_paused = true)]
async fn usage_is_read_at_once_and_cpu_usage_after_one_interval() {
    local!(async {
        let fixture = Fixture::new();
        let mut running = start(fixture.backends());
        running.until_available().await;
        assert_eq!(**running.snapshot.borrow(), SystemState::default());

        align(Duration::from_secs(2)).await;
        let demanded = Instant::now();
        running
            .mailbox
            .demand(reading(Some(Duration::from_secs(2)), None, &["*"]));
        let snapshot = until(&mut running.snapshot, |snapshot| {
            snapshot.memory.is_some() && rows(snapshot, "*").is_some()
        })
        .await;
        assert_eq!(demanded.elapsed(), Duration::ZERO);
        assert_eq!(snapshot.cpu, None);
        assert_eq!(
            snapshot.memory,
            Some(Memory {
                total: 16 << 30,
                available: 8 << 30,
                cached: 2 << 30,
                swap_total: 4 << 30,
                swap_free: 4 << 30,
                history: vec![0.5],
            })
        );
        assert_eq!(
            snapshot.load,
            Some(LoadAverage {
                one: 0.5,
                five: 0.75,
                fifteen: 1.0,
            })
        );
        assert_eq!(snapshot.uptime, Some(Duration::from_millis(3_725_500)));
        assert_eq!(
            rows(&snapshot, "*"),
            Some(vec![("nvme".into(), 38.85), ("coretemp".into(), 55.0)])
        );

        // CPU 0 busy all the time, CPU 1 idle all the time
        fixture.cpu(&[(200, 200, 1000), (150, 150, 400), (50, 50, 600)]);
        let snapshot = until(&mut running.snapshot, |snapshot| snapshot.cpu.is_some()).await;
        assert_tick(demanded.elapsed(), Duration::from_secs(2));
        assert_eq!(
            snapshot.cpu,
            Some(CpuUsage {
                total: 0.5,
                cores: vec![1.0, 0.0],
                history: vec![0.5],
            })
        );

        fixture.cpu(&[(400, 400, 1000), (300, 300, 400), (50, 50, 600)]);
        let snapshot = until(&mut running.snapshot, |snapshot| {
            snapshot
                .cpu
                .as_ref()
                .is_some_and(|cpu| cpu.history.len() == 2)
        })
        .await;
        assert_eq!(
            snapshot.cpu.clone().map(|cpu| cpu.history),
            Some(vec![0.5, 1.0])
        );
        assert_eq!(
            snapshot.memory.clone().map(|memory| memory.history),
            Some(vec![0.5, 0.5, 0.5]),
            "one used share for each usage sample"
        );

        // the history ends with the reading
        running.mailbox.demand(reading(None, None, &[]));
        until(&mut running.snapshot, |snapshot| snapshot.memory.is_none()).await;
        running
            .mailbox
            .demand(reading(Some(Duration::from_secs(2)), None, &[]));
        let snapshot = until(&mut running.snapshot, |snapshot| snapshot.memory.is_some()).await;
        assert_eq!(
            snapshot.memory.clone().map(|memory| memory.history),
            Some(vec![0.5])
        );
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn only_the_selected_sensors_are_read_at_the_usage_interval_or_a_default() {
    local!(async {
        let fixture = Fixture::new();
        let mut running = start(fixture.backends());
        running.until_available().await;
        let mut cpu = watch(
            &fixture,
            "sys/class/hwmon/hwmon1/temp1_input",
            WatchMask::CLOSE_NOWRITE,
        );
        let mut other = watch(
            &fixture,
            "sys/class/hwmon/hwmon0/temp1_input",
            WatchMask::CLOSE_NOWRITE,
        );

        // without usage: at once, then every 3 s
        align(Duration::from_secs(3)).await;
        let started = Instant::now();
        running.mailbox.demand(reading(None, None, &["cpu"]));
        let snapshot = until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "cpu") == Some(vec![("coretemp".into(), 55.0)])
        })
        .await;
        read_once(&mut cpu, 1).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(snapshot.memory, None, "usage isn't read for sensors");
        assert_eq!(
            rows(&snapshot, "cpu"),
            Some(vec![("coretemp".into(), 55.0)])
        );
        assert!(unread(&mut other), "a sensor that isn't selected was read");
        fixture.write("sys/class/hwmon/hwmon1/temp1_input", "56000\n");
        until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "cpu")
                .is_some_and(|rows| rows.iter().any(|(_, value)| (value - 56.0).abs() < 1e-9))
        })
        .await;
        assert_tick(started.elapsed(), Duration::from_secs(3));
        read_once(&mut cpu, 1).await;
        assert!(unread(&mut other));

        // with usage: the usage interval, and a wider selection reads at once
        align(Duration::from_secs(2)).await;
        let widened = Instant::now();
        running.mailbox.demand(reading(
            Some(Duration::from_secs(2)),
            None,
            &["cpu", "nvme"],
        ));
        until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "cpu").is_some() && rows(snapshot, "nvme").is_some()
        })
        .await;
        assert_eq!(widened.elapsed(), Duration::ZERO);
        assert!(!unread(&mut other));
        fixture.write("sys/class/hwmon/hwmon1/temp1_input", "57000\n");
        until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "cpu")
                .is_some_and(|rows| rows.iter().any(|(_, value)| (value - 57.0).abs() < 1e-9))
        })
        .await;
        assert_tick(widened.elapsed(), Duration::from_secs(2));

        // a selector that leaves the live set takes its answer with it
        running
            .mailbox
            .demand(reading(Some(Duration::from_secs(2)), None, &["nvme"]));
        let snapshot = until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "cpu").is_none() && rows(snapshot, "nvme").is_some()
        })
        .await;
        assert_eq!(rows(&snapshot, "nvme"), Some(vec![("nvme".into(), 38.85)]));

        // no selectors: no answers, and usage goes on
        running
            .mailbox
            .demand(reading(Some(Duration::from_secs(2)), None, &[]));
        until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "nvme").is_none() && snapshot.memory.is_some()
        })
        .await;
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn processes_are_listed_by_their_cpu_time_over_the_interval() {
    if as_root("processes_are_listed_by_their_cpu_time_over_the_interval") {
        return;
    }
    local!(async {
        let fixture = Fixture::new();
        let mut running = start(fixture.backends());
        running.until_available().await;
        let mut inotify = Inotify::init().unwrap();
        for stat in ["proc/100/stat", "proc/300/stat"] {
            inotify
                .watches()
                .add(fixture.path(stat), WatchMask::CLOSE_NOWRITE)
                .unwrap();
        }

        align(Duration::from_secs(1)).await;
        let demanded = Instant::now();
        running
            .mailbox
            .demand(reading(None, Some(Duration::from_secs(1)), &[]));
        // the first sample, which has nothing to compare with
        read_once(&mut inotify, 2).await;
        fixture.process(
            100,
            "firefox",
            1000 + ticks(1.5),
            50_000,
            uid(),
            b"firefox\0--new-window\0",
        );
        let snapshot = until(&mut running.snapshot, |snapshot| {
            !snapshot.processes.is_empty()
        })
        .await;
        assert_tick(demanded.elapsed(), Duration::from_secs(1));
        assert_eq!(
            snapshot.processes,
            [
                Process {
                    id: ProcessId {
                        pid: 100,
                        started: 1000,
                    },
                    name: "firefox".into(),
                    command: "firefox --new-window".into(),
                    // one and a half CPUs of the fixture's two
                    cpu: 0.75,
                    memory: 50_000 * page_size(),
                    own: true,
                },
                Process {
                    id: ProcessId {
                        pid: 300,
                        started: 3000,
                    },
                    name: "kworker/0:1".into(),
                    command: String::new(),
                    cpu: 0.0,
                    memory: 0,
                    own: false,
                },
            ]
        );
        let by_memory: Vec<u32> = snapshot
            .processes_by_memory
            .iter()
            .map(|process| process.id.pid)
            .collect();
        assert_eq!(by_memory, [100, 300]);
        running.shutdown().await;
    });
}

#[tokio::test(start_paused = true)]
async fn ending_the_demand_ends_every_timer() {
    local!(async {
        let fixture = Fixture::new();
        let mut running = start(fixture.backends());
        running.until_available().await;

        running.mailbox.demand(reading(
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(1)),
            &["*"],
        ));
        until(&mut running.snapshot, |snapshot| {
            snapshot.cpu.is_some()
                && !snapshot.processes.is_empty()
                && rows(snapshot, "*").is_some()
        })
        .await;

        running.mailbox.demand(reading(None, None, &[]));
        let snapshot = until(&mut running.snapshot, |snapshot| {
            **snapshot == SystemState::default() && rows(snapshot, "*").is_none()
        })
        .await;
        let mut inotify = Inotify::init().unwrap();
        for watched in [
            "proc",
            "proc/stat",
            "proc/meminfo",
            "proc/loadavg",
            "proc/uptime",
            "proc/100/stat",
            "sys/class/hwmon/hwmon0/temp1_input",
        ] {
            inotify
                .watches()
                .add(fixture.path(watched), WatchMask::OPEN | WatchMask::ACCESS)
                .unwrap();
        }

        running.snapshot.borrow_and_update();
        tokio::time::sleep(A_DAY).await;
        assert!(unread(&mut inotify), "something was read without demand");
        assert!(!running.snapshot.has_changed().unwrap());
        assert_eq!(*snapshot, SystemState::default());
        running.shutdown().await;
    });
}

/// A `sleep` of the test's own, the only kind of process these tests signal.
fn sleeper() -> Child {
    std::process::Command::new("sleep")
        .arg("600")
        .stdin(Stdio::null())
        .spawn()
        .expect("these tests need sleep on PATH")
}

/// The real identity of a child, from the real `/proc`, as `System.signal` names it.
fn identity(child: &Child) -> ProcessId {
    let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
    let (_, fields) = stat.rsplit_once(") ").unwrap();
    // field 22, counted from the state, which is field 3
    let started = fields.split_whitespace().nth(22 - 3).unwrap();
    ProcessId {
        pid: child.id(),
        started: started.parse().unwrap(),
    }
}

fn signal(process: ProcessId, signal: SignalKind) -> Signal {
    Signal {
        process_id: format!("{}:{}", process.pid, process.started),
        signal,
    }
}

async fn exit_of(mut child: Child) -> ExitStatus {
    timeout(
        PATIENCE,
        atria_core::spawn_blocking(move || child.wait().unwrap()),
    )
    .await
    .expect("the process didn't end")
    .unwrap()
}

#[tokio::test]
async fn the_users_process_is_ended_with_the_signal_asked_for() {
    local!(async {
        let fixture = Fixture::new();
        let mut running = start(Backends {
            proc: PathBuf::from("/proc"),
            sys: fixture.path("sys"),
            os_release: fixture.path("etc/os-release"),
        });
        running.until_available().await;

        for (kind, number) in [(SignalKind::Term, 15), (SignalKind::Kill, 9)] {
            let child = sleeper();
            let key = running.call(signal(identity(&child), kind));
            assert_eq!(exit_of(child).await.signal(), Some(number), "{kind:?}");
            assert_eq!(
                running.attempt_ended(&key).await,
                AttemptValue::DONE,
                "{kind:?}"
            );
        }
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_process_that_ended_or_isnt_the_users_is_left_alone() {
    if as_root("a_process_that_ended_or_isnt_the_users_is_left_alone") {
        return;
    }
    local!(async {
        let fixture = Fixture::new();
        let mut child = sleeper();
        let id = identity(&child);
        // the child as another user's process
        fixture.process(id.pid, "sleep", 0, 0, 0, b"sleep\x00600\x00");
        fixture.write(
            &format!("proc/{}/stat", id.pid),
            &fs::read_to_string(format!("/proc/{}/stat", id.pid)).unwrap(),
        );

        let mut real = start(Backends {
            proc: PathBuf::from("/proc"),
            sys: fixture.path("sys"),
            os_release: fixture.path("etc/os-release"),
        });
        real.until_available().await;
        // a later process with the same pid
        let reused = ProcessId {
            started: id.started + 1,
            ..id
        };
        let key = real.call(signal(reused, SignalKind::Kill));
        assert_eq!(
            real.attempt_ended(&key)
                .await
                .failure::<SystemFailureReason>()
                .map(|failure| failure.reason),
            Some(SystemFailureReason::NotFound)
        );
        assert!(child.try_wait().unwrap().is_none(), "the process ended");

        let mut fake = start(fixture.backends());
        fake.until_available().await;
        let key = fake.call(signal(id, SignalKind::Kill));
        assert_eq!(
            fake.attempt_ended(&key)
                .await
                .failure::<SystemFailureReason>()
                .map(|failure| failure.reason),
            Some(SystemFailureReason::NotAllowed)
        );
        assert!(child.try_wait().unwrap().is_none(), "the process ended");

        real.shutdown().await;
        fake.shutdown().await;
        child.kill().unwrap();
        child.wait().unwrap();
    });
}

/// A sensor file that answers after `delay`, like a driver that asks its hardware: a named pipe
/// served by a thread of the test. Returns how many reads it has answered.
fn slow_sensor(fixture: &Fixture, delay: Duration) -> Arc<AtomicUsize> {
    fixture.write("sys/class/hwmon/hwmon3/name", "dell_ddv\n");
    fixture.write("sys/class/hwmon/hwmon3/temp1_label", "CPU\n");
    let pipe = fixture.path("sys/class/hwmon/hwmon3/temp1_input");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &pipe,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o644),
        0,
    )
    .unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let answered = Arc::clone(&reads);
    #[expect(
        clippy::disallowed_methods,
        reason = "the thread plays hardware that takes this long to answer"
    )]
    std::thread::spawn(move || {
        loop {
            // blocks until a reader opens the pipe
            let Ok(mut file) = fs::OpenOptions::new().write(true).open(&pipe) else {
                return;
            };
            answered.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(delay);
            let _gone = file.write_all(b"52000\n");
            drop(file);
            // a reopened pipe would feed a reader that hasn't seen the end yet
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    reads
}

/// Real time: a read has to take real time to be slow. The fixture can't be slow, a pipe can.
#[tokio::test]
async fn a_slow_sensor_is_read_once() {
    local!(async {
        let delay = Duration::from_millis(30);
        let fixture = Fixture::new();
        let reads = slow_sensor(&fixture, delay);
        let mut running = start(fixture.backends());
        running.until_available().await;
        running.mailbox.demand(reading(
            Some(Duration::from_millis(250)),
            None,
            &["dell_ddv/CPU"],
        ));
        let snapshot = until(&mut running.snapshot, |snapshot| {
            rows(snapshot, "dell_ddv/CPU").is_some()
        })
        .await;
        assert_eq!(
            rows(&snapshot, "dell_ddv/CPU"),
            Some(vec![("dell_ddv".into(), 52.0)])
        );

        // five more usage ticks, none of which reads the slow sensor again
        tokio::time::sleep(Duration::from_millis(1400)).await;
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        running.shutdown().await;
    });
}
