//! The [`System`] service: usage, sensors, disks and processes are sampled on timers that run
//! only while a counting window reads or asks for them, and processes are signalled.

use std::collections::{BTreeSet, VecDeque};
use std::convert::Infallible;
use std::future::{Future, ready};
use std::path::{Path, PathBuf};
use std::time::Duration;

use atria_core::actor::{Attempt, Ctx, Done, Failure, Needs, Service, Surface, Work};
use atria_core::definition::PropertyId;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::disk::{self, DiskError, Space};
use crate::machine;
use crate::processes::{Ranked, Sampler};
use crate::sensors::{Hwmon, Selection};
use crate::signal;
use crate::state::{CpuUsage, LoadAverage, Memory, ProcessId, SensorReading, SystemState};
use crate::usage::{self, CpuTimes};
use crate::view::{
    Disk, Sensors, Signal, SystemFailureReason, SystemView, disk, process_id, sensor,
    signal_failure,
};

/// The longest interval; longer ones would only mean a value that never refreshes.
const LONGEST: Duration = Duration::from_hours(1);
/// How often sensors are read when no usage is: temperatures move slowly.
const SENSORS_EVERY: Duration = Duration::from_secs(3);
/// How often disks are read: they fill slowly, and a read may wait on a network mount.
const DISKS_EVERY: Duration = Duration::from_secs(30);
/// How many samples [`CpuUsage::history`] and [`Memory::history`] keep.
pub const HISTORY: usize = 60;
/// How many processes each list holds.
const PROCESSES: usize = 10;

/// The properties one usage sample fills.
const USAGE: [PropertyId; 4] = [
    SystemView::CPU,
    SystemView::MEMORY,
    SystemView::LOAD,
    SystemView::UPTIME,
];
/// The properties one process sample fills.
const PROCESS_LISTS: [PropertyId; 2] = [SystemView::PROCESSES, SystemView::PROCESSES_BY_MEMORY];

/// Where the service reads from. Each is explicit, so that a test reads a fixture tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The proc filesystem, `/proc`.
    pub proc: PathBuf,
    /// The sysfs filesystem, `/sys`; its `class/hwmon` holds the temperature sensors.
    pub sys: PathBuf,
    /// The operating system's identification, `/etc/os-release`.
    pub os_release: PathBuf,
}

impl Backends {
    /// The machine's own: `/proc`, and `/sys` or the directory `$ATRIA_TEST_SYSTEM_SYSFS` names.
    /// A test session sets the variable, so its sensors are the fakes' and never the machine's.
    #[must_use]
    pub fn system() -> Self {
        Self {
            proc: PathBuf::from("/proc"),
            sys: std::env::var_os("ATRIA_TEST_SYSTEM_SYSFS")
                .map_or_else(|| PathBuf::from("/sys"), PathBuf::from),
            os_release: PathBuf::from("/etc/os-release"),
        }
    }
}

/// The reads in flight; a tick that finds its part busy waits for the next one.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one independent flag for each part that is read"
)]
#[derive(Debug, Default)]
struct Busy {
    usage: bool,
    sensors: bool,
    disks: bool,
    processes: bool,
}

/// The system service. A run has nothing to connect to: it publishes at once, and reads only what
/// the windows need, each part on the blocking pool, since some hwmon drivers ask their hardware
/// and a process scan reads a file per process.
#[derive(Debug)]
pub struct System {
    backends: Backends,
    /// The user the shell runs as, whose processes it may signal.
    uid: u32,
    /// The CPU times of the last usage sample, for the next one's usage.
    last_cpu: Option<CpuTimes>,
    /// The total CPU usage of the last samples.
    cpu_history: VecDeque<f64>,
    /// The used share of memory of the last samples.
    memory_history: VecDeque<f64>,
    /// The sensors the selectors matched; kept after the last ask ends, so that a later ask finds
    /// the sensors again with what this selection learned of the slow ones.
    selection: Option<Selection>,
    /// The selectors changed: the next read finds the sensors again.
    reselect: bool,
    /// Present while processes are read and none of its samples is in flight.
    sampler: Option<Sampler>,
    busy: Busy,
    /// The paths whose last read failed, so that a path that stays unreadable warns once.
    unreadable: BTreeSet<String>,
}

/// What one pass over the selected sensors read.
#[derive(Debug)]
struct Sensed {
    selectors: BTreeSet<String>,
    selection: Selection,
    readings: Vec<SensorReading>,
}

/// What the blocking job that sends a signal hands back: the process, the attempt to end, and
/// how it went.
type SignalOutcome = (
    ProcessId,
    Attempt<SystemFailureReason>,
    Result<(), crate::SignalError>,
);

type UsageRead = (
    Option<CpuTimes>,
    Option<Memory>,
    Option<LoadAverage>,
    Option<Duration>,
);

/// The shortest rate any of `fields` is read at.
fn shortest(needs: &Needs<System>, fields: &[PropertyId]) -> Option<Duration> {
    fields
        .iter()
        .filter_map(|field| needs.rate(*field))
        .min()
        .map(|rate| rate.min(LONGEST))
}

impl Service for System {
    const NAME: &'static str = "system";
    type Config = Backends;
    type State = SystemState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<SystemView>()
            .failure::<SystemFailureReason>()
            .action(Self::signal)
            .query::<Sensors>()
            .query::<Disk>();
    }

    fn start(
        backends: &Backends,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Infallible>> {
        // a procfs file never waits, so the one read at the start doesn't hold the runtime
        let host_name = std::fs::read_to_string(backends.proc.join("sys/kernel/hostname"))
            .map(|name| name.trim().to_owned())
            .unwrap_or_default();
        let os_name = std::fs::read_to_string(&backends.os_release)
            .map(|text| machine::os_name(&text))
            .unwrap_or_default();
        let cpu_model = std::fs::read_to_string(backends.proc.join("cpuinfo"))
            .map(|text| machine::cpu_model(&text))
            .unwrap_or_default();
        ctx.publish(SystemState {
            host_name,
            os_name,
            cpu_model,
            ..SystemState::default()
        });
        ready(Ok(Self {
            backends: backends.clone(),
            uid: rustix::process::getuid().as_raw(),
            last_cpu: None,
            cpu_history: VecDeque::new(),
            memory_history: VecDeque::new(),
            selection: None,
            reselect: false,
            sampler: None,
            busy: Busy::default(),
            unreadable: BTreeSet::new(),
        }))
    }

    /// One timer for each part that is read; nothing without a reader.
    ///
    /// Usage at the shortest rate of its four properties, the sensors at that rate too (every 3 s
    /// without usage) for all the selectors asked, the disks every 30 s for all the paths asked,
    /// and the processes at the shortest rate of the two lists.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        let usage = shortest(needs, &USAGE);
        if let Some(rate) = usage {
            work.every("usage", rate, Self::sample_usage)
                .on_stop(Self::stop_usage);
        }
        let selectors = selectors(needs);
        if !selectors.is_empty() {
            // a new set is a new item, which reads at once
            work.every_for(
                "sensors",
                selectors,
                usage.unwrap_or(SENSORS_EVERY),
                Self::sample_sensors,
            )
            .on_stop(Self::stop_sensors);
        }
        let paths = disk_paths(needs);
        if !paths.is_empty() {
            // a new set is a new item, which reads at once
            work.every_for("disks", paths, DISKS_EVERY, Self::sample_disks);
        }
        if let Some(rate) = shortest(needs, &PROCESS_LISTS) {
            work.every("processes", rate, Self::sample_processes)
                .on_stop(Self::stop_processes);
        }
        work
    }
}

impl System {
    /// Sends `signal` to the process, if it's still running and the user owns it.
    fn signal(
        &mut self,
        Signal {
            process_id: id,
            signal,
        }: Signal,
        ctx: &mut Ctx<Self>,
    ) -> Done<SystemFailureReason> {
        let Some(process) = process_id(&id) else {
            return Err(Failure::new(
                SystemFailureReason::Invalid,
                "not a process id",
            ));
        };
        let proc = self.backends.proc.clone();
        let uid = self.uid;
        let pending = ctx.attempt();
        ctx.spawn_blocking(
            move || (process, pending, signal::end(&proc, process, signal, uid)),
            Self::signalled,
        );
        Ok(())
    }

    fn sample_usage(&mut self, ctx: &mut Ctx<Self>) {
        if std::mem::replace(&mut self.busy.usage, true) {
            return;
        }
        let proc = self.backends.proc.clone();
        ctx.spawn_blocking(move || read_usage(&proc), Self::usage_read);
    }

    fn usage_read(&mut self, read: UsageRead, ctx: &mut Ctx<Self>) {
        self.busy.usage = false;
        // a result that comes after the last reader left would fill what was just emptied
        if shortest(ctx.needs(), &USAGE).is_none() {
            return;
        }
        let (cpu, memory, load, uptime) = read;
        let usage = self
            .last_cpu
            .as_ref()
            .zip(cpu.as_ref())
            .map(|(earlier, later)| usage::usage(earlier, later))
            .map(|usage| self.with_history(usage));
        self.last_cpu = cpu;
        let memory = memory
            .as_ref()
            .map(|memory| self.with_memory_history(memory));
        ctx.update(|state| {
            state.cpu = usage;
            state.memory = memory;
            state.load = load;
            state.uptime = uptime;
        });
    }

    /// No window reads usage: the next read starts from nothing, so a graph is only full once
    /// usage has been read for a while.
    fn stop_usage(&mut self, ctx: &mut Ctx<Self>) {
        self.last_cpu = None;
        self.cpu_history.clear();
        self.memory_history.clear();
        ctx.update(|state| {
            state.cpu = None;
            state.memory = None;
            state.load = None;
            state.uptime = None;
        });
    }

    /// `usage` with its total appended to the history.
    fn with_history(&mut self, usage: CpuUsage) -> CpuUsage {
        push_history(&mut self.cpu_history, usage.total);
        CpuUsage {
            history: self.cpu_history.iter().copied().collect(),
            ..usage
        }
    }

    /// `memory` with its used share appended to the history.
    fn with_memory_history(&mut self, memory: &Memory) -> Memory {
        push_history(&mut self.memory_history, used_share(memory));
        Memory {
            history: self.memory_history.iter().copied().collect(),
            ..memory.clone()
        }
    }

    fn sample_sensors(&mut self, selectors: &BTreeSet<String>, ctx: &mut Ctx<Self>) {
        if std::mem::replace(&mut self.busy.sensors, true) {
            return;
        }
        let hwmon = self.backends.sys.join("class/hwmon");
        let selectors = selectors.clone();
        let selection = self.selection.take();
        let reselect = std::mem::take(&mut self.reselect);
        let interval = shortest(ctx.needs(), &USAGE).unwrap_or(SENSORS_EVERY);
        ctx.spawn_blocking(
            move || {
                let (selection, readings) =
                    read_sensors(&hwmon, &selectors, selection, reselect, interval);
                Sensed {
                    selectors,
                    selection,
                    readings,
                }
            },
            Self::sensors_read,
        );
    }

    fn sensors_read(&mut self, sensed: Sensed, ctx: &mut Ctx<Self>) {
        self.busy.sensors = false;
        let Sensed {
            selectors,
            selection,
            readings,
        } = sensed;
        self.selection = Some(selection);
        for selector in &selectors {
            let rows = readings
                .iter()
                .filter(|reading| reading.selector == *selector)
                .map(sensor)
                .collect();
            ctx.answer(
                &Sensors {
                    selector: selector.clone(),
                },
                rows,
            );
        }
        // the selectors changed while this pass ran, and the tick of the new set found it busy
        let asked = self::selectors(ctx.needs());
        if !asked.is_empty() && asked != selectors {
            self.sample_sensors(&asked, ctx);
        }
    }

    /// The selectors changed or ended: the next read finds the sensors again, keeping what the
    /// old selection learned of slow ones.
    fn stop_sensors(&mut self, _selectors: &BTreeSet<String>, _ctx: &mut Ctx<Self>) {
        self.reselect = true;
    }

    fn sample_disks(&mut self, paths: &BTreeSet<String>, ctx: &mut Ctx<Self>) {
        if std::mem::replace(&mut self.busy.disks, true) {
            return;
        }
        let paths = paths.clone();
        ctx.spawn_blocking(
            move || {
                paths
                    .into_iter()
                    .map(|path| {
                        let read = disk::read(Path::new(&path));
                        (path, read)
                    })
                    .collect::<Vec<_>>()
            },
            Self::disks_read,
        );
    }

    fn disks_read(&mut self, read: Vec<(String, Result<Space, DiskError>)>, ctx: &mut Ctx<Self>) {
        self.busy.disks = false;
        let mut done = BTreeSet::new();
        for (path, read) in read {
            let query = Disk { path };
            match read {
                Ok(space) => {
                    self.first_failure(&query.path, true);
                    ctx.answer(&query, disk(space));
                }
                Err(error) => {
                    if self.first_failure(&query.path, false) {
                        warn!(path = query.path, ?error, "can't read the disk");
                    }
                }
            }
            done.insert(query.path);
        }
        // the paths changed while this pass ran, and the tick of the new set found it busy
        let asked = disk_paths(ctx.needs());
        if !asked.is_empty() && asked != done {
            self.sample_disks(&asked, ctx);
        }
    }

    /// Whether a read of `path` is its first failure since it last succeeded: a path that stays
    /// unreadable would otherwise warn every pass.
    fn first_failure(&mut self, path: &str, read: bool) -> bool {
        if read {
            self.unreadable.remove(path);
            false
        } else {
            self.unreadable.insert(path.to_owned())
        }
    }

    fn sample_processes(&mut self, ctx: &mut Ctx<Self>) {
        if std::mem::replace(&mut self.busy.processes, true) {
            return;
        }
        let mut sampler = self
            .sampler
            .take()
            .unwrap_or_else(|| Sampler::new(self.backends.proc.clone(), PROCESSES, self.uid));
        let now = Instant::now();
        ctx.spawn_blocking(
            move || {
                let ranked = sampler.sample(now);
                (sampler, ranked)
            },
            Self::processes_read,
        );
    }

    fn processes_read(&mut self, read: (Sampler, Option<Ranked>), ctx: &mut Ctx<Self>) {
        self.busy.processes = false;
        // a sampler kept past the last reader would compare with a sample from long ago
        if shortest(ctx.needs(), &PROCESS_LISTS).is_none() {
            return;
        }
        let (sampler, ranked) = read;
        self.sampler = Some(sampler);
        if let Some(ranked) = ranked {
            ctx.update(|state| {
                state.processes = ranked.by_cpu;
                state.processes_by_memory = ranked.by_memory;
            });
        }
    }

    fn stop_processes(&mut self, ctx: &mut Ctx<Self>) {
        self.sampler = None;
        ctx.update(|state| {
            state.processes.clear();
            state.processes_by_memory.clear();
        });
    }

    fn signalled(&mut self, (process, pending, ended): SignalOutcome, _ctx: &mut Ctx<Self>) {
        match ended {
            Ok(()) => {
                debug!(pid = process.pid, "signalled");
                pending.done();
            }
            Err(reason) => {
                warn!(pid = process.pid, ?reason, "can't signal");
                pending.fail(signal_failure(&reason));
            }
        }
    }
}

/// The selectors the windows ask with, each once.
fn selectors(needs: &Needs<System>) -> BTreeSet<String> {
    needs
        .queries::<Sensors>()
        .map(|ask| ask.selector.clone())
        .collect()
}

/// The paths the windows ask the disk of, each once.
fn disk_paths(needs: &Needs<System>) -> BTreeSet<String> {
    needs
        .queries::<Disk>()
        .map(|ask| ask.path.clone())
        .collect()
}

fn read_usage(proc: &Path) -> UsageRead {
    (
        usage::read(&proc.join("stat")).and_then(|text| usage::parse_stat(&text)),
        usage::read(&proc.join("meminfo")).and_then(|text| usage::parse_meminfo(&text)),
        usage::read(&proc.join("loadavg")).and_then(|text| usage::parse_loadavg(&text)),
        usage::read(&proc.join("uptime")).and_then(|text| usage::parse_uptime(&text)),
    )
}

/// The selection for `selectors` read once: `selection` if it's still valid, else found again with
/// what the old one knew. A selection with a file gone is found again at once, for the hwmon
/// numbers may have changed.
fn read_sensors(
    hwmon: &Path,
    selectors: &BTreeSet<String>,
    selection: Option<Selection>,
    reselect: bool,
    interval: Duration,
) -> (Selection, Vec<SensorReading>) {
    let find = |earlier: Option<&Selection>| {
        let mut found = Hwmon::discover(hwmon).select(selectors);
        if let Some(earlier) = earlier {
            found.inherit(earlier);
        }
        found
    };
    let mut selection = match selection {
        Some(selection) if !reselect => selection,
        earlier => find(earlier.as_ref()),
    };
    let mut readings = selection.read(interval);
    if readings.stale {
        selection = find(Some(&selection));
        readings = selection.read(interval);
    }
    (selection, readings.sensors)
}

/// `1 - available / total`, 0 for no memory at all.
#[expect(
    clippy::cast_precision_loss,
    reason = "a share of byte counts: rounding beyond 2^53 bytes doesn't matter"
)]
fn used_share(memory: &Memory) -> f64 {
    if memory.total == 0 {
        return 0.0;
    }
    (1.0 - memory.available as f64 / memory.total as f64).clamp(0.0, 1.0)
}

/// Appends `total`, dropping the oldest samples beyond [`HISTORY`].
fn push_history(history: &mut VecDeque<f64>, total: f64) {
    if history.len() >= HISTORY {
        history.pop_front();
    }
    history.push_back(total);
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fs;
    use std::io;
    use std::path::Path;

    use crate::signal::SignalKind;
    use atria_core::definition::{Demanded, Service as _, Value, check_generated};
    use inotify::{Inotify, WatchMask};
    use tempfile::TempDir;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn write(dir: &TempDir, relative: &str, text: &str) {
        let path = dir.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A `/proc` with usage files and a `/sys` with a drive and a CPU package sensor.
    fn fixture() -> (TempDir, Backends) {
        let dir = TempDir::new().unwrap();
        write(
            &dir,
            "proc/stat",
            "cpu 100 0 100 800 0 0 0 0 0 0\ncpu0 100 0 100 800 0 0 0 0 0 0\n",
        );
        write(
            &dir,
            "proc/meminfo",
            "MemTotal: 1000 kB\nMemAvailable: 500 kB\nCached: 100 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
        );
        write(&dir, "proc/uptime", "10.00 5.00\n");
        write(&dir, "proc/loadavg", "0.50 0.75 1.00 2/345 6789\n");
        write(&dir, "sys/class/hwmon/hwmon0/name", "nvme\n");
        write(&dir, "sys/class/hwmon/hwmon0/temp1_input", "38850\n");
        write(&dir, "sys/class/hwmon/hwmon1/name", "coretemp\n");
        write(&dir, "sys/class/hwmon/hwmon1/temp1_input", "55000\n");
        write(&dir, "sys/class/hwmon/hwmon1/temp1_label", "Package id 0\n");
        let backends = Backends {
            proc: dir.path().join("proc"),
            sys: dir.path().join("sys"),
            os_release: dir.path().join("os-release"),
        };
        (dir, backends)
    }

    fn reading(
        usage: Option<Duration>,
        processes: Option<Duration>,
        selectors: &[&str],
    ) -> Needs<System> {
        let mut needs = Needs::default();
        if let Some(rate) = usage {
            needs = needs.read_every(SystemView::CPU, rate);
        }
        if let Some(rate) = processes {
            needs = needs.read_every(SystemView::PROCESSES, rate);
        }
        selectors
            .iter()
            .fold(needs, |needs, name| needs.query(selector(name)))
    }

    fn selector(selector: &str) -> Sensors {
        Sensors {
            selector: selector.into(),
        }
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&System::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs() {
        let (_dir, backends) = fixture();
        let mut ctx = Ctx::detached();
        let system = System::start(&backends, &mut ctx).await.unwrap();
        let cases = [
            (reading(None, None, &[]), vec![]),
            (
                reading(Some(2 * SECOND), None, &[]),
                vec!["usage[()](2s, ())"],
            ),
            (
                reading(None, Some(3 * SECOND), &[]),
                vec!["processes[()](3s, ())"],
            ),
            (
                reading(Some(Duration::from_millis(100)), Some(Duration::MAX), &[]),
                vec!["usage[()](100ms, ())", "processes[()](3600s, ())"],
            ),
            (
                reading(None, None, &["nvme", "cpu", "nvme"]),
                vec!["sensors[{\"cpu\", \"nvme\"}](3s, {\"cpu\", \"nvme\"})"],
            ),
            (
                reading(Some(SECOND), None, &["cpu"]),
                vec!["usage[()](1s, ())", "sensors[{\"cpu\"}](1s, {\"cpu\"})"],
            ),
        ];
        for (needs, expected) in cases {
            assert_eq!(system.work(&needs).described(), expected);
        }
    }

    #[test]
    fn the_shortest_rate_of_a_sample_s_properties_wins() {
        let needs = Needs::default()
            .read_every(SystemView::MEMORY, 5 * SECOND)
            .read_every(SystemView::UPTIME, 2 * SECOND)
            .read_every(SystemView::PROCESSES_BY_MEMORY, 7 * SECOND);
        assert_eq!(shortest(&needs, &USAGE), Some(2 * SECOND));
        assert_eq!(shortest(&needs, &PROCESS_LISTS), Some(7 * SECOND));
    }

    #[test]
    fn what_the_windows_read_and_ask_reaches_the_demand() {
        let definition = System::definition();
        let mut demanded = Demanded::default();
        demanded.read(SystemView::CPU);
        demanded.read(SystemView::PROCESSES);
        demanded.call("System", "processes-every", vec![Value::Number(500.0)], 1.0);
        demanded.call("System", "sensors", vec![Value::from("cpu")], 1.0);
        let demand = definition.demand(&demanded, &mut |_| {});
        assert_eq!(demand.rate(SystemView::CPU), Some(2 * SECOND));
        assert_eq!(
            demand.rate(SystemView::PROCESSES),
            Some(Duration::from_millis(500))
        );
        assert_eq!(demand.rate(SystemView::MEMORY), None);
        assert_eq!(demand.queries::<Sensors>().count(), 1);
    }

    #[tokio::test]
    async fn a_usage_read_fills_the_state_and_one_that_arrives_after_the_last_reader_is_dropped() {
        let (_dir, backends) = fixture();
        let mut ctx = Ctx::detached();
        let mut system = System::start(&backends, &mut ctx).await.unwrap();
        ctx.set_needs(&reading(Some(SECOND), None, &[]));
        system.sample_usage(&mut ctx);
        system.sample_usage(&mut ctx);
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        let state = ctx.published().clone();
        assert_eq!(state.memory.map(|memory| memory.total), Some(1000 << 10));
        assert_eq!(state.uptime, Some(Duration::from_secs(10)));
        assert!(
            !system.busy.usage,
            "the second tick found the first read running"
        );

        ctx.set_needs(&reading(None, None, &[]));
        system.stop_usage(&mut ctx);
        system.sample_usage(&mut ctx);
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        assert_eq!(*ctx.published(), SystemState::default());
    }

    #[tokio::test]
    async fn a_usage_tick_leaves_the_sensor_selection_and_its_files_alone() {
        let (dir, backends) = fixture();
        let mut ctx = Ctx::detached();
        let mut system = System::start(&backends, &mut ctx).await.unwrap();
        ctx.set_needs(&reading(Some(SECOND), None, &["cpu"]));
        let cpu = BTreeSet::from(["cpu".to_owned()]);
        system.sample_sensors(&cpu, &mut ctx);
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        assert_eq!(ctx.answer_of(&selector("cpu")).map(Vec::len), Some(1));

        // discovery opens the name file of every device; nothing may once the selection is kept
        let inotify = Inotify::init().unwrap();
        inotify
            .watches()
            .add(
                dir.path().join("sys/class/hwmon/hwmon1/name"),
                WatchMask::OPEN,
            )
            .unwrap();
        system.sample_usage(&mut ctx);
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        system.sample_sensors(&cpu, &mut ctx);
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        let mut inotify = inotify;
        assert_matches!(
            inotify.read_events(&mut [0; 1024]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn selectors_that_changed_during_a_pass_are_read_when_it_ends() {
        let (_dir, backends) = fixture();
        let mut ctx = Ctx::detached();
        let mut system = System::start(&backends, &mut ctx).await.unwrap();
        ctx.set_needs(&reading(None, None, &["cpu"]));
        let cpu = BTreeSet::from(["cpu".to_owned()]);
        system.sample_sensors(&cpu, &mut ctx);
        // the old set stops and the new set's tick finds the pass busy
        system.stop_sensors(&cpu, &mut ctx);
        ctx.set_needs(&reading(None, None, &["cpu", "nvme"]));
        system.sample_sensors(
            &BTreeSet::from(["cpu".to_owned(), "nvme".to_owned()]),
            &mut ctx,
        );
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        assert_eq!(ctx.answer_of(&selector("nvme")).map(Vec::len), Some(1));
    }

    fn disk_demand(paths: &[&str]) -> Needs<System> {
        paths.iter().fold(Needs::default(), |needs, path| {
            needs.query(Disk {
                path: (*path).into(),
            })
        })
    }

    #[tokio::test]
    async fn two_windows_asking_the_same_path_read_it_once() {
        let (_dir, backends) = fixture();
        let system = System::start(&backends, &mut Ctx::detached())
            .await
            .unwrap();
        let paths = disk_paths(&disk_demand(&["/", "/home", "/"]));
        assert_eq!(paths, BTreeSet::from(["/".to_owned(), "/home".to_owned()]));
        assert_eq!(
            system.work(&disk_demand(&["/", "/"])).described(),
            vec!["disks[{\"/\"}](30s, {\"/\"})"]
        );
    }

    #[tokio::test]
    async fn a_pass_reads_a_directory_and_leaves_one_that_isnt_there_empty() {
        let (dir, backends) = fixture();
        let mut ctx = Ctx::detached();
        let mut system = System::start(&backends, &mut ctx).await.unwrap();
        let here = dir.path().to_str().unwrap().to_owned();
        let gone = dir.path().join("none").to_str().unwrap().to_owned();
        ctx.set_needs(&disk_demand(&[&here, &gone]));
        let paths = disk_paths(ctx.needs());
        system.sample_disks(&paths, &mut ctx);
        system.sample_disks(&paths, &mut ctx);
        Ctx::settle(&mut system, &mut ctx).await.unwrap();
        assert!(!system.busy.disks);
        let answer = ctx.answer_of(&Disk { path: here.clone() }).unwrap();
        assert!(answer.total > 0.0);
        assert!(ctx.answer_of(&Disk { path: gone }).is_none());
    }

    #[tokio::test]
    async fn an_unreadable_path_warns_once_until_it_has_been_read() {
        let (_dir, backends) = fixture();
        let mut system = System::start(&backends, &mut Ctx::detached())
            .await
            .unwrap();
        assert!(system.first_failure("/gone", false));
        assert!(!system.first_failure("/gone", false));
        assert!(system.first_failure("/other", false));
        assert!(!system.first_failure("/gone", true));
        assert!(system.first_failure("/gone", false));
    }

    #[tokio::test]
    async fn a_signal_for_an_id_that_doesnt_parse_is_refused_invalid() {
        let (_dir, backends) = fixture();
        let mut ctx = Ctx::detached();
        let mut system = System::start(&backends, &mut ctx).await.unwrap();
        let refused = system.signal(
            Signal {
                process_id: "not an id".into(),
                signal: SignalKind::Kill,
            },
            &mut ctx,
        );
        assert_matches!(
            refused,
            Err(failure) if failure.reason == SystemFailureReason::Invalid
        );
    }

    #[test]
    fn signals_have_an_attempt_and_sensors_have_none() {
        let definition = System::definition();
        let global = &definition.globals[0];
        assert_eq!(
            global
                .actions
                .iter()
                .find(|action| action.name == "signal")
                .and_then(|action| action.attempt)
                .map(|attempt| attempt.callback),
            Some("signal-attempt")
        );
        assert_eq!(global.queries[0].attempt, None);
        assert_eq!(global.queries[1].attempt, None);
    }

    #[test]
    fn the_used_share_is_what_is_not_available() {
        let memory = |total, available| Memory {
            total,
            available,
            cached: 0,
            swap_total: 0,
            swap_free: 0,
            history: Vec::new(),
        };
        assert_eq!(used_share(&memory(16, 4)), 0.75);
        assert_eq!(used_share(&memory(0, 0)), 0.0);
        assert_eq!(used_share(&memory(8, 9)), 0.0, "more available than total");
    }

    #[test]
    fn the_history_keeps_the_last_samples() {
        let mut history = VecDeque::new();
        for sample in 0..=u32::try_from(HISTORY).unwrap() {
            push_history(&mut history, f64::from(sample));
        }
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history.front(), Some(&1.0));
        assert_eq!(
            history.back(),
            Some(&f64::from(u32::try_from(HISTORY).unwrap()))
        );
    }
}
