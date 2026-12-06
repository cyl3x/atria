//! The published state: plain data. Reading it from `/proc` and `/sys` is the other modules'.

use std::time::Duration;

/// The system service's state. What nothing reads is empty: usage (CPU, memory, load, uptime) and
/// processes each fill in while a window reads them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemState {
    /// The machine's name, read when the service starts.
    pub host_name: String,
    /// The operating system's name, read when the service starts; empty when unknown.
    pub os_name: String,
    /// The processor's model, read when the service starts; empty when unknown.
    pub cpu_model: String,
    /// CPU usage over the last interval; `None` until the second sample after usage is read.
    pub cpu: Option<CpuUsage>,
    /// Memory and swap; `None` unless usage is read.
    pub memory: Option<Memory>,
    /// The load average; `None` unless usage is read.
    pub load: Option<LoadAverage>,
    /// The time since boot, from `/proc/uptime`; `None` unless usage is read.
    pub uptime: Option<Duration>,
    /// The processes using the most CPU over the last interval, the busiest first. Empty until
    /// the second sample after processes are read.
    pub processes: Vec<Process>,
    /// The processes using the most memory, the biggest first; read together with
    /// [`processes`](Self::processes), so empty until the same sample.
    pub processes_by_memory: Vec<Process>,
}

/// CPU usage over an interval, as fractions of the time from 0 to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuUsage {
    /// All CPUs together.
    pub total: f64,
    /// Each CPU by its number, those online through the interval.
    pub cores: Vec<f64>,
    /// [`total`](Self::total) of the last [`HISTORY`](crate::HISTORY) samples at most, the oldest
    /// first and the current one last. It builds up while usage is read and is empty again
    /// after.
    pub history: Vec<f64>,
}

/// Memory and swap in bytes, from `/proc/meminfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct Memory {
    /// All usable memory.
    pub total: u64,
    /// The kernel's estimate of what can be used without swapping (`MemAvailable`): free memory
    /// plus caches it can drop. Used memory is `total - available`.
    pub available: u64,
    /// The page cache (`Cached`), which the kernel drops when memory is needed; part of
    /// [`available`](Self::available), not additional to it.
    pub cached: u64,
    /// All swap; 0 without swap.
    pub swap_total: u64,
    /// Unused swap.
    pub swap_free: u64,
    /// The used share, `1 - available / total`, of the last [`HISTORY`](crate::HISTORY) samples
    /// at most, the oldest first and the current one last. It builds up while usage is read and
    /// is empty again after.
    pub history: Vec<f64>,
}

/// The number of runnable and waiting tasks, averaged over 1, 5, and 15 minutes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadAverage {
    /// Over the last minute.
    pub one: f64,
    /// Over the last 5 minutes.
    pub five: f64,
    /// Over the last 15 minutes.
    pub fifteen: f64,
}

/// One hwmon temperature sensor, as one selector matched it.
#[derive(Debug, Clone, PartialEq)]
pub struct SensorReading {
    /// The selector that matched it, as `System.sensors` was asked with it.
    pub selector: String,
    /// The hwmon device's name, such as `coretemp`, `k10temp`, `nvme`, or `amdgpu`.
    pub device: String,
    /// The sensor's label, such as `Package id 0` or `Composite`; `temp1` and so on for a sensor
    /// without one.
    pub label: String,
    /// The reading, in °C.
    pub value: f64,
    /// The critical value, in °C, that the device reports for the sensor; `None` when it doesn't
    /// say.
    pub critical: Option<f64>,
}

/// A process.
#[derive(Debug, Clone, PartialEq)]
pub struct Process {
    /// Which process it is, as `System.signal` names it.
    pub id: ProcessId,
    /// The kernel's name for it (`comm`): the executable's name, at most 15 bytes.
    pub name: String,
    /// Its command line, the arguments joined by spaces; empty for kernel threads.
    pub command: String,
    /// CPU usage over the last interval as a share of all online CPUs together, 0 idle to 1 every
    /// CPU busy with this process.
    pub cpu: f64,
    /// Resident memory in bytes.
    pub memory: u64,
    /// Whether the user the shell runs as owns it, so it can be ended.
    pub own: bool,
}

/// A process's identity: its pid, and when it started, which tells it apart from a later process
/// that gets the same pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcessId {
    /// The process id.
    pub pid: u32,
    /// When it started, in clock ticks after boot (`starttime` in `/proc/<pid>/stat`).
    pub started: u64,
}

/// Why a process couldn't be signalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalError {
    /// The process has ended, or its pid belongs to another process now.
    Ended,
    /// Another user owns the process; the service signals only the user's own.
    NotOwned,
    /// The kernel refused, with its message.
    Refused(String),
}
