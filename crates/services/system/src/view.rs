//! What the `System` global shows, asks and answers, and the projection from the published
//! [`SystemState`] onto it.

use std::time::Duration;

use atria_core::actor::Failure;
use atria_core::definition::{Action, Project, Query, Shape, View, failure_reason};

use crate::disk::Space;
use crate::signal::SignalKind;
use crate::state::{LoadAverage, Memory};
use crate::{CpuUsage, Process, ProcessId, SensorReading, SignalError, SystemState};

/// CPU usage over the last interval, as fractions of the time, 0 idle to 1 busy.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct SystemCpu {
    /// All CPUs together.
    pub total: f64,
    /// Each CPU that was online through the interval, in the order of its number.
    pub cores: Vec<f64>,
    /// `total` of the last 60 samples at most, the oldest first and the current one last. It
    /// builds up while `cpu` is read and is empty again once it isn't, so a graph is only full if
    /// something has read it for a while.
    pub history: Vec<f64>,
}

/// Memory and swap, in bytes.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct SystemMemory {
    /// All usable memory.
    pub total: f64,
    /// What can be used without swapping: free memory and caches that can be dropped. Used
    /// memory is `total - available`.
    pub available: f64,
    /// The page cache, which the kernel drops when memory is needed; part of `available`, not
    /// additional to it.
    pub cached: f64,
    /// All swap; 0 without swap.
    pub swap_total: f64,
    /// Unused swap.
    pub swap_free: f64,
    /// The used share of memory, `1 - available / total`, 0 to 1, of the last 60 samples at most,
    /// the oldest first and the current one last. It builds up while `memory` is read and is empty
    /// again once it isn't, so a graph is only full if something has read it for a while.
    pub history: Vec<f64>,
}

/// How many tasks are running or waiting to run, averaged over 1, 5, and 15 minutes.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct SystemLoad {
    /// The average over 1 minute.
    pub one: f64,
    /// The average over 5 minutes.
    pub five: f64,
    /// The average over 15 minutes.
    pub fifteen: f64,
}

/// A filesystem's size in bytes, as `System.disk` answers it. `df`'s percentage is
/// `used / (used + available)`, which a config can match: `available` leaves out the free blocks
/// only root may use, and `used` doesn't count them.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct SystemDisk {
    /// The filesystem's size.
    pub total: f64,
    /// `total` minus all free blocks, those only root may use too.
    pub used: f64,
    /// What an unprivileged user can still write.
    pub available: f64,
}

/// A sensor, as one selector of `System.sensors` matched it.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct SystemSensor {
    /// Identifies the row: the device and label.
    pub id: String,
    /// The hwmon device, such as `coretemp`, `k10temp`, `nvme`, or `amdgpu`.
    pub device: String,
    /// The sensor's label, such as `Package id 0` or `Composite`; `temp1` and so on without one.
    pub label: String,
    /// The reading, in °C.
    pub value: f64,
    /// The critical value, in °C, the device reports; meaningful while `has-critical`.
    #[shape(has_doc = "Whether `critical` is known: it is meaningful only while this is true.")]
    pub critical: Option<f64>,
}

/// A process.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct SystemProcess {
    /// Which process it is, which `System.signal` takes; another process that later gets the same
    /// pid has another id.
    pub id: String,
    /// Its process id.
    pub pid: u32,
    /// The executable's name, at most 15 bytes.
    pub name: String,
    /// Its command line; empty for kernel threads.
    pub command: String,
    /// CPU usage over the last interval as a share of all CPUs together, 0 idle to 1 every CPU
    /// busy with it: like `SystemCpu.total`, so a process using one core of four is 0.25.
    pub cpu: f64,
    /// Resident memory in bytes.
    pub memory: f64,
    /// Whether the user owns it, so `System.signal` can end it.
    pub signalable: bool,
}

/// Why a signal wasn't sent: what `System.signal-attempt` says when it has failed. The shared
/// reasons are all it needs: a process that ended is `not-found`, another user's process
/// `not-allowed`, and the kernel's refusal `failed` with its message.
#[failure_reason(
    failed = "The kernel refused; `detail` says why.",
    not_found = "The process has ended, or its pid belongs to another process now.",
    not_allowed = "Another user owns the process (the service signals only the user's own).",
    invalid = "The id isn't a process id."
)]
pub enum SystemFailureReason {}

/// CPU, memory, uptime, load, temperature sensors, disk usage, and the busiest processes, from
/// the system service, which reads `/proc`, `/sys` and `statvfs`.
///
/// Nothing announces these values, so they are read on a timer, and only while a counting window
/// reads them: `cpu`, `memory`, `load` and `uptime` are one sample, as are the two process lists.
/// The temperature sensors are read for the `System.sensors(selector)` calls a counting window's
/// binding makes, which some drivers make slow, so a window calls it only where it shows them.
/// The disk sizes are read for the `System.disk(path)` calls the same way, which costs one
/// `statvfs` per asked path every 30 seconds while shown.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "System")]
pub struct SystemView {
    /// The machine's name, as `hostname` prints it. Read when the service starts: a change while
    /// the shell runs shows after a restart.
    pub host_name: String,
    /// The operating system's name, as its `os-release` calls it (`PRETTY_NAME`, else `NAME`),
    /// such as `Fedora Linux 40 (Workstation)`; empty when unknown. Read when the service starts.
    pub os_name: String,
    /// The first processor's model, as `/proc/cpuinfo` names it, such as
    /// `13th Gen Intel(R) Core(TM) i7-1365U`; empty where the kernel gives none. Read when the
    /// service starts.
    pub cpu_model: String,
    /// CPU usage; meaningful while `has-cpu`, one interval after it is first read.
    #[view(
        rate = "2s",
        has_doc = "Whether `cpu` is known: it is meaningful only while this is true."
    )]
    pub cpu: Option<SystemCpu>,
    /// Memory and swap; meaningful while `has-memory`.
    #[view(
        rate = "2s",
        has_doc = "Whether `memory` is known: it is meaningful only while this is true."
    )]
    pub memory: Option<SystemMemory>,
    /// The load average; meaningful while `has-load`.
    #[view(
        rate = "2s",
        has_doc = "Whether `load` is known: it is meaningful only while this is true."
    )]
    pub load: Option<SystemLoad>,
    /// The time since boot; meaningful while `has-uptime`.
    #[view(
        rate = "2s",
        has_doc = "Whether `uptime` is known: it is meaningful only while this is true."
    )]
    pub uptime: Option<Duration>,
    /// The ten processes using the most CPU, the busiest first, keyed by `id`, from the second
    /// read on.
    #[view(key = id, rate = "3s")]
    pub processes: Vec<SystemProcess>,
    /// The ten processes using the most memory, the biggest first, keyed by `id`; read together
    /// with `processes`, so it fills at the same time.
    #[view(key = id, rate = "3s")]
    pub processes_by_memory: Vec<SystemProcess>,
}

/// Sends a signal to a process the user owns. Its attempt (`signal-attempt`) is `busy` while the
/// signal is sent, then `done`, or `failed`: `not-found` for a process that ended, `not-allowed`
/// for another user's, `invalid` for an id that isn't one, `failed` with the kernel's message.
/// Refused at once while the service isn't running.
#[derive(Debug, Action)]
#[action(command, no_wait, target = process_id, attempt)]
pub struct Signal {
    /// The process, as its `SystemProcess.id`.
    pub process_id: String,
    /// The signal to send.
    pub signal: SignalKind,
}

/// The size of the filesystem `path` is on, in bytes; all 0 (`total` is 0) before the first read.
///
/// The disks are read at once for every path a counting window's binding calls this with, then
/// every 30 seconds while any is shown: one `statvfs` per asked path, all in one pass on the
/// blocking pool. A path that can't be read keeps its last answer and is logged at `warn`. A hung
/// network mount holds that pass, so the passes never pile up, and the other paths answer late.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = SystemDisk)]
pub struct Disk {
    /// Any path on the filesystem, such as `/` or `/home`.
    pub path: String,
}

/// The sensors one selector matches, one row each, by device and then sensor number; empty until
/// the first read. A sensor that can't be read is left out, and so is a device that is off, so
/// reading doesn't wake it.
///
/// The selector is `cpu`, the CPU's sensor, found automatically (`coretemp`'s package,
/// `k10temp`'s or `zenpower`'s `Tdie`, then `Tctl`, `cpu_thermal`); `device/label`, one sensor of
/// a hwmon device, such as `dell_ddv/CPU`; `device`, all of that device's sensors, such as `nvme`;
/// or `*`, every sensor. One that matches nothing answers an empty list. Ask for `*` only where
/// all are listed, since every sensor read costs.
///
/// The sensors are read while a counting window's binding calls this, once for the selectors of
/// all windows together, at once and then at the shortest rate any of `cpu`, `memory`, `load` and
/// `uptime` is read at, or every 3 seconds without one. A binding that skips the call reads
/// nothing, and an element that is only invisible still evaluates a `for` over it: put the call
/// under an `if` that follows what is shown.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<SystemSensor>)]
pub struct Sensors {
    /// Which sensors.
    pub selector: String,
}

impl Project<SystemState> for SystemView {
    fn project(state: &SystemState, (): &()) -> Self {
        Self {
            host_name: state.host_name.clone(),
            os_name: state.os_name.clone(),
            cpu_model: state.cpu_model.clone(),
            cpu: state.cpu.as_ref().map(cpu),
            memory: state.memory.as_ref().map(memory),
            load: state.load.map(load),
            uptime: state.uptime,
            processes: state.processes.iter().map(process).collect(),
            processes_by_memory: state.processes_by_memory.iter().map(process).collect(),
        }
    }
}

/// A process's id as `SystemProcess.id` shows it: its pid and start time, `PID:STARTED`.
fn process_id_text(id: ProcessId) -> String {
    format!("{}:{}", id.pid, id.started)
}

/// The id `text` shows, `None` for one that doesn't parse.
pub(crate) fn process_id(text: &str) -> Option<ProcessId> {
    let (pid, started) = text.split_once(':')?;
    Some(ProcessId {
        pid: pid.parse().ok()?,
        started: started.parse().ok()?,
    })
}

#[expect(
    clippy::cast_precision_loss,
    reason = "byte counts shown to a person: rounding beyond 2^53 bytes doesn't matter"
)]
fn bytes(bytes: u64) -> f64 {
    bytes as f64
}

fn cpu(cpu: &CpuUsage) -> SystemCpu {
    SystemCpu {
        total: cpu.total,
        cores: cpu.cores.clone(),
        history: cpu.history.clone(),
    }
}

fn memory(memory: &Memory) -> SystemMemory {
    SystemMemory {
        total: bytes(memory.total),
        available: bytes(memory.available),
        cached: bytes(memory.cached),
        swap_total: bytes(memory.swap_total),
        swap_free: bytes(memory.swap_free),
        history: memory.history.clone(),
    }
}

fn load(load: LoadAverage) -> SystemLoad {
    SystemLoad {
        one: load.one,
        five: load.five,
        fifteen: load.fifteen,
    }
}

/// What `System.disk` answers for one read.
pub(crate) fn disk(space: Space) -> SystemDisk {
    SystemDisk {
        total: bytes(space.total),
        used: bytes(space.used),
        available: bytes(space.available),
    }
}

/// The row of `System.sensors` for one reading.
pub(crate) fn sensor(sensor: &SensorReading) -> SystemSensor {
    SystemSensor {
        id: format!("{}/{}", sensor.device, sensor.label),
        device: sensor.device.clone(),
        label: sensor.label.clone(),
        value: sensor.value,
        critical: sensor.critical,
    }
}

fn process(process: &Process) -> SystemProcess {
    SystemProcess {
        id: process_id_text(process.id),
        pid: process.id.pid,
        name: process.name.clone(),
        command: process.command.clone(),
        cpu: process.cpu.clamp(0.0, 1.0),
        memory: bytes(process.memory),
        signalable: process.own,
    }
}

/// Why `error` failed a signal, in the words of the failure reasons.
pub(crate) fn signal_failure(error: &SignalError) -> Failure<SystemFailureReason> {
    match error {
        SignalError::Ended => Failure::new(SystemFailureReason::NotFound, "the process has ended"),
        SignalError::NotOwned => Failure::new(
            SystemFailureReason::NotAllowed,
            "another user owns the process",
        ),
        SignalError::Refused(message) => Failure::new(SystemFailureReason::Failed, message),
    }
}

#[cfg(test)]
mod tests {
    use atria_core::definition::{Service as _, Value};
    use atria_test_support::Properties;

    use crate::System;

    use super::*;

    fn id() -> ProcessId {
        ProcessId {
            pid: 4242,
            started: 987_654,
        }
    }

    fn firefox(cpu: f64, memory: u64) -> Process {
        Process {
            id: id(),
            name: "firefox".into(),
            command: "/usr/bin/firefox --new-window".into(),
            cpu,
            memory,
            own: true,
        }
    }

    fn state() -> SystemState {
        SystemState {
            host_name: "workstation".into(),
            os_name: "Testix".into(),
            cpu_model: "Sample CPU".into(),
            cpu: Some(CpuUsage {
                total: 0.25,
                cores: vec![0.5, 0.0],
                history: vec![0.1, 0.25],
            }),
            memory: Some(Memory {
                total: 16 << 30,
                available: 8 << 30,
                cached: 2 << 30,
                swap_total: 0,
                swap_free: 0,
                history: vec![0.4, 0.5],
            }),
            load: Some(LoadAverage {
                one: 0.5,
                five: 0.25,
                fifteen: 0.125,
            }),
            uptime: Some(Duration::from_secs(3725)),
            processes: vec![firefox(0.15, 1 << 30)],
            processes_by_memory: vec![firefox(0.01, 2 << 30)],
        }
    }

    fn view(state: &SystemState) -> SystemView {
        SystemView::project(state, &())
    }

    #[test]
    fn the_view_shows_what_the_service_published() {
        let view = view(&state());
        assert_eq!(view.cpu.as_ref().map(|cpu| cpu.total), Some(0.25));
        assert_eq!(view.cpu.map(|cpu| cpu.history), Some(vec![0.1, 0.25]));
        let memory = view.memory.unwrap();
        assert_eq!(
            (memory.total, memory.available),
            (17_179_869_184.0, 8_589_934_592.0)
        );
        assert_eq!(memory.history, vec![0.4, 0.5]);
        assert_eq!(view.load.map(|load| load.fifteen), Some(0.125));
        assert_eq!(view.processes[0].id, "4242:987654");
        assert_eq!(view.processes[0].pid, 4242);
        assert_eq!(view.processes_by_memory[0].memory, 2_147_483_648.0);
    }

    #[test]
    fn what_isnt_known_is_empty() {
        let view = view(&SystemState::default());
        assert_eq!(view, SystemView::default());
        let definition = System::definition();
        let written = Properties::of(&definition.globals[0], Some(&SystemState::default()));
        for has in ["has-cpu", "has-memory", "has-load", "has-uptime"] {
            assert_eq!(written.get(has), Some(&Value::Bool(false)), "{has}");
        }
    }

    #[test]
    fn uptime_is_milliseconds_and_the_history_a_list() {
        let definition = System::definition();
        let state = SystemState {
            uptime: Some(Duration::from_secs(90)),
            cpu: state().cpu,
            ..SystemState::default()
        };
        let written = Properties::of(&definition.globals[0], Some(&state));
        assert_eq!(written.get("uptime"), Some(&Value::Number(90_000.0)));
        let cpu = written.get("cpu").unwrap();
        assert_eq!(
            cpu.field("history")
                .and_then(Value::as_list)
                .map(<[_]>::len),
            Some(2)
        );
    }

    #[test]
    fn a_process_s_cpu_is_a_fraction_of_the_machine() {
        assert_eq!(process(&firefox(0.25, 0)).cpu, 0.25);
        assert_eq!(process(&firefox(3.0, 0)).cpu, 1.0);
        assert_eq!(process(&firefox(-0.5, 0)).cpu, 0.0);
    }

    #[test]
    fn a_signal_error_is_a_shared_reason_with_the_kernels_words_for_a_refusal() {
        let failure = |error: SignalError| signal_failure(&error);
        assert_eq!(
            failure(SignalError::Ended).reason,
            SystemFailureReason::NotFound
        );
        assert_eq!(
            failure(SignalError::NotOwned).reason,
            SystemFailureReason::NotAllowed
        );
        let refused = failure(SignalError::Refused("Operation not permitted".into()));
        assert_eq!(refused.reason, SystemFailureReason::Failed);
        assert_eq!(refused.detail, "Operation not permitted");
    }

    #[test]
    fn process_ids_come_back_from_their_text() {
        assert_eq!(process_id(&process_id_text(id())), Some(id()));
        for text in ["4242", "a:1", "4242:", "-1:5"] {
            assert_eq!(process_id(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_sensor_row_is_named_by_its_device_and_label() {
        let row = sensor(&SensorReading {
            selector: "cpu".into(),
            device: "coretemp".into(),
            label: "Package id 0".into(),
            value: 48.0,
            critical: Some(100.0),
        });
        assert_eq!(row.id, "coretemp/Package id 0");
        assert_eq!(row.critical, Some(100.0));
    }
}
