//! The `System` global of the `@atria` library: CPU usage, memory, load, uptime, temperature
//! sensors and the busiest processes, read from `/proc` and `/sys` only while a counting window
//! reads them, and signals for the user's own processes.
//!
//! # Notes
//!
//! - **Polled, so only while read:** no event announces these values. `cpu`, `memory`, `load` and
//!   `uptime` are one sample, as are `processes` and `processes-by-memory`: each is rate-driven
//!   (2 s and 3 s for a plain read, `<property>-every(interval)` for another interval, at most an
//!   hour), and a sample runs at the shortest rate of its properties over all
//!   counting windows. The sensors are queries: `System.sensors(selector)` is read for every
//!   selector a counting window's binding calls, in one pass for all of them, at the usage rate
//!   (every 3 s without usage), and read at once when the set of selectors changes. A part is
//!   read at once, then at multiples of its interval on the wall clock, so parts and other
//!   services that are due together share a wakeup; a late tick is skipped, never made up in a
//!   burst, and a part's state is emptied when its last reader leaves. Without a reader there is
//!   no timer.
//! - **Reads on the blocking pool,** one `atria_core::spawn_blocking` job per sample, counted for
//!   the service in `msg stats`: some hwmon drivers ask their hardware (SMBus, the embedded
//!   controller, a drive), and a process scan reads a file per process. A tick that finds its
//!   part's previous read still running waits for the next one. The roots come from [`Backends`],
//!   so tests read fixture trees.
//! - **Disks:** `System.disk(path)` is a query like the sensors: `statvfs` for every path a
//!   counting window's binding calls it with, in one pass on the blocking pool at once when the set
//!   of paths changes, then every 30 s while any is asked, since disks fill slowly. A pass that
//!   finds the last one still running is skipped, so a hung network mount (NFS, sshfs) holds one
//!   worker and nothing piles up. A path that can't be read keeps its last answer (the empty one
//!   before any read), and the service logs at `warn` the first time it fails and again only after
//!   a read of it has succeeded in between.
//! - **Not sysinfo:** it hardcodes `/proc` and `/sys`, so tests would read the machine, and
//!   signals by a bare pid (`kill(2)`), which can reach a process that reused it. What the service
//!   needs is a few hundred lines on `std` and rustix, which the workspace has.
//! - **Signals:** `System.signal(process-id, signal)` names a process by pid and start time and
//!   goes through a pidfd; `System.signal-attempt(process-id)` is `busy` while it is sent and
//!   `done` or `failed` (`not-found` for a process that ended, `not-allowed` for another user's,
//!   `failed` with the kernel's message). It is refused at once while the service is unavailable.
//! - **Recovery:** the service has no backend that can be missing, so the global has no `available`; a read that
//!   panics on the blocking pool fails the run, which restarts after a backoff.

mod disk;
mod processes;
mod sensors;
mod service;
mod signal;
mod state;
mod usage;
mod view;

pub use service::{Backends, HISTORY, System};
pub use signal::SignalKind;
pub use state::{
    CpuUsage, LoadAverage, Memory, Process, ProcessId, SensorReading, SignalError, SystemState,
};
pub use view::{
    Disk, Sensors, Signal, SystemCpu, SystemDisk, SystemFailureReason, SystemLoad, SystemMemory,
    SystemProcess, SystemSensor, SystemView,
};
