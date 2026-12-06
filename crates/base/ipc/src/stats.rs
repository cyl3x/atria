//! What `atria msg stats` and `atria msg why` answer with: the shell's numbers about itself, as
//! plain data.
//!
//! Sizes are in bytes, times in milliseconds unless the field says otherwise. Every field has a
//! default, so a client reads an answer from a shell that has fewer of them.

use serde::{Deserialize, Serialize};

use crate::protocol::{Instances, SurfaceRole};

/// The numbers [`Request::Stats`](crate::Request::Stats) asks for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// The whole process.
    pub process: Process,
    /// The loaded config.
    pub config: Config,
    /// Every window, one entry for each instance.
    pub windows: Vec<WindowStats>,
    /// The services that run or that the loaded config wants, one entry for each library global.
    pub services: Vec<Service>,
    /// What each service's tasks and blocking jobs cost since start, by the name of the service
    /// in the logs. A service with several globals (`protocols`) is one entry.
    pub tasks: Vec<Task>,
    /// What the programs the config runs repeatedly cost since start: a source's command, a
    /// script, `Exec.run`. Each row lasts while the program is configured.
    pub helpers: Vec<Helper>,
    /// What the shell keeps for reuse.
    pub caches: Vec<Cache>,
}

/// The process, read from `/proc/self` and the allocator when asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Process {
    /// Time since the process started.
    pub uptime_ms: u64,
    /// Resident memory.
    pub memory: Memory,
    /// The allocator's own books.
    pub heap: Heap,
    /// Threads in the process.
    pub threads: u32,
    /// CPU time of all threads since start, user and system, threads that ended included, from
    /// the process CPU clock in milliseconds.
    pub cpu_ms: u64,
    /// Context switches of all threads since start where the thread gave up the CPU.
    pub voluntary_switches: u64,
    /// Context switches of all threads since start where the kernel took the CPU away.
    pub involuntary_switches: u64,
    /// CPU time since start, summed by thread name (`services`, `services-blocki`, the main
    /// thread's). The ended threads of the services runtime's blocking pool count in
    /// `services-blocki`, the name `comm` keeps in 15 bytes; any other ended thread counts in
    /// [`cpu_ms`](Self::cpu_ms) only, so the sum can be lower.
    pub thread_cpu: Vec<ThreadCpu>,
}

/// The CPU time of the threads that share a name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadCpu {
    /// The thread name (`comm`).
    pub name: String,
    /// How many threads have it now; 0 for the blocking pool's entry while none of its threads is
    /// alive.
    pub threads: u32,
    /// Their CPU time since start, user and system, in microseconds. Ended threads count only for
    /// the services runtime's blocking pool.
    pub cpu_us: u64,
}

/// Resident memory, from `/proc/self/smaps_rollup`, `status` and the `[heap]` mapping of `smaps`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// Proportional set size: shared pages count for their share.
    pub pss: u64,
    /// The anonymous part of [`pss`](Self::pss): the heap, stacks, and everything else private.
    pub pss_anon: u64,
    /// The file-backed part of [`pss`](Self::pss): the binary and the libraries.
    pub pss_file: u64,
    /// Resident set size.
    pub rss: u64,
    /// The anonymous part of [`rss`](Self::rss).
    pub rss_anon: u64,
    /// The file-backed part of [`rss`](Self::rss).
    pub rss_file: u64,
    /// Resident bytes of the `[heap]` mapping (`brk`), the main arena.
    pub heap_mapping: u64,
    /// What the process holds on a GPU, which the kernel charges to it as well; `None` without a
    /// GPU whose driver reports it (the software renderer, llvmpipe).
    pub gpu: Option<Gpu>,
}

/// GPU memory, from the usage stats of the process's DRM files (`/proc/self/fdinfo`), over every
/// client and memory region.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gpu {
    /// Every buffer the process holds, shared ones included.
    pub total: u64,
    /// The resident part of [`total`](Self::total); 0 where the driver doesn't say.
    pub resident: u64,
    /// The part of [`total`](Self::total) the kernel may take back under pressure: mostly Mesa's
    /// cache of freed buffers; 0 where the driver doesn't say.
    pub purgeable: u64,
}

/// The allocator's books (glibc's `mallinfo2`; zeros elsewhere).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Heap {
    /// Bytes handed out and not freed, memory-mapped chunks included.
    pub in_use: u64,
    /// Bytes freed and kept by the allocator, resident or not.
    pub free: u64,
}

/// The loaded config: what compiling and loading it cost, recorded when it loaded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// How often a config loaded since the shell started: the first load and every reload.
    pub loads: u32,
    /// How long the last load's compile took, both stages of a first load together.
    pub compile_ms: u64,
    /// The heap before the last compile.
    pub before_compile: Mark,
    /// The heap right after it: the compiler's temporary state is still in it.
    pub after_compile: Mark,
    /// The heap after the free pages were handed back to the kernel.
    pub after_trim: Mark,
    /// What the last load's compiles added to the heap, in bytes. A first load compiles in two
    /// stages with the first's windows between them: each stage counts alone, and the marks are
    /// the first's.
    pub compile_heap: u64,
    /// What was compiled.
    pub size: CompiledSize,
}

impl Config {
    /// Adds a compile that took the heap from `before` to `after_trim`.
    pub fn add_compile_heap(&mut self, before: &Mark, after_trim: &Mark) {
        self.compile_heap = self
            .compile_heap
            .saturating_add(after_trim.heap.in_use.saturating_sub(before.heap.in_use));
    }
}

/// The heap at one moment of a load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mark {
    /// The allocator's books.
    pub heap: Heap,
    /// Anonymous resident memory of the process (`/proc/self/statm`: resident minus shared).
    pub rss_anon: u64,
}

/// The lowered item tree of a config: what every window instance is made from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompiledSize {
    /// Components, the config's and the library's, that something instantiates.
    pub components: u64,
    /// Elements that draw or lay out: rectangles, text, images, and so on.
    pub items: u64,
    /// Properties, declared and generated.
    pub properties: u64,
    /// Property bindings and initial values.
    pub bindings: u64,
    /// `for` and `if` blocks.
    pub repeaters: u64,
    /// Global singletons, the library's among them.
    pub globals: u64,
}

/// One window, one instance of a window kind.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a wire format of independent flags"
)]
pub struct WindowStats {
    /// Its layer-shell namespace.
    pub namespace: String,
    /// The component of the config it is made from.
    pub kind: String,
    /// Whether its kind makes one window or one on every output.
    pub instances: Instances,
    /// Whether it exists hidden until shown, `LayerWindow.starts-hidden`.
    pub starts_hidden: bool,
    /// What it is on screen; a `Logic` is never mapped and counts as if shown, so the
    /// counts of what hidden windows hold leave it out.
    pub role: SurfaceRole,
    /// The output it's on; `None` for a window that follows none.
    pub output: Option<String>,
    /// Whether it's shown.
    pub shown: bool,
    /// Whether a strip along its edge waits to show it, `LayerWindow.reveal-edge`: only while it
    /// is hidden.
    pub reveal_strip: bool,
    /// Its logical size.
    pub width: u32,
    /// Its logical size.
    pub height: u32,
    /// Its scale, in thousandths (1000 is 1.0, 2000 is 2.0).
    pub scale_milli: u32,
    /// Heap in use that creating the instance and its window adapter (with FemtoVG, its GL
    /// context's program) added, when it was created; `None` where the allocator doesn't tell.
    /// Memory-mapped chunks count whole, resident or not.
    pub creation_heap: Option<i64>,
    /// Anonymous resident memory the same creation added. Other threads' allocations meanwhile
    /// are in both numbers.
    pub creation_rss: Option<i64>,
    /// How it draws.
    pub frames: Frames,
    /// What it reads, asks and places of services now (`Network.traffic`, `Power.devices`); empty
    /// while the window doesn't count.
    pub demand: Vec<String>,
    /// When its first frame was committed, in milliseconds since the process started (the
    /// `first frame` milestone's clock); `None` before it.
    pub first_frame_ms: Option<u64>,
    /// `CLOCK_MONOTONIC` nanoseconds of the last frame's commit; `None` before the first. A test
    /// reads its own `CLOCK_MONOTONIC` before an action and measures the latency against this.
    pub last_frame_ns: Option<u64>,
    /// Where the pointer is over the window, from its last enter or motion; `None` while it is
    /// elsewhere.
    pub pointer: Option<PointerAt>,
    /// What the runtime asked the compositor for, for a layer-shell window; `None` for any other
    /// (a lock window, a normal window).
    pub placement: Option<Placement>,
    /// The title of a normal window, with its `namespace` as the app id; `None` for any other.
    pub title: Option<String>,
    /// `CLOCK_MONOTONIC` nanoseconds of the first frame committed since the window was last shown;
    /// `None` while it is hidden and before its first frame after showing. For a window that starts
    /// hidden, a test measures how long it took to appear after `Shell.show` against it.
    pub shown_frame_ns: Option<u64>,
    /// Whether the compositor has given the keyboard to this window now, which is what
    /// `Surface.keyboard-focused` shows inside it.
    pub keyboard_focused: bool,
}

/// What a layer-shell window asked the compositor for, as `wlr-layer-shell` takes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    /// The edges it is anchored to.
    pub anchors: Anchors,
    /// Its distance from them, in logical pixels.
    pub margins: Margins,
    /// The space it reserves along its edge, in logical pixels: 0 for none, -1 to ignore what
    /// others reserve.
    pub exclusive_zone: i32,
}

/// The output edges a layer-shell window is anchored to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one independent flag per edge, as the protocol has them"
)]
pub struct Anchors {
    /// Anchored to the top edge.
    pub top: bool,
    /// Anchored to the bottom edge.
    pub bottom: bool,
    /// Anchored to the left edge.
    pub left: bool,
    /// Anchored to the right edge.
    pub right: bool,
}

/// A layer-shell window's distance from the edges it is anchored to, in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Margins {
    /// From the top edge.
    pub top: i32,
    /// From the right edge.
    pub right: i32,
    /// From the bottom edge.
    pub bottom: i32,
    /// From the left edge.
    pub left: i32,
}

/// A pointer's place over a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointerAt {
    /// Distance from the window's left edge, in its logical pixels.
    pub x: f64,
    /// Distance from the window's top edge, in its logical pixels.
    pub y: f64,
}

/// What a window's renderer did since the window was created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Frames {
    /// Frames drawn.
    pub drawn: u64,
    /// Mean time of a frame's render call, in microseconds.
    pub mean_us: u64,
    /// Longest render call, in microseconds.
    pub max_us: u64,
    /// Frames drawn in the last minute.
    pub last_minute: u32,
}

/// A running service as its global shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Service {
    /// The library global.
    pub global: String,
    /// Whether it provides its state; `None` when it hasn't said, as in-process services such as
    /// `Clock` and `Icons` never do.
    pub available: Option<bool>,
    /// Why it isn't available (`starting`, `restarting`, `not running`, `no permission`, `in use`,
    /// `not configured`, `not supported`); empty while it is, and when `available` is `None`.
    pub unavailable_reason: String,
    /// Updates that reached the UI thread: snapshots, and for some services what they read.
    pub snapshots: u64,
    /// Time since the last of them; `None` if none came yet.
    pub last_snapshot_ms_ago: Option<u64>,
    /// The costly reads, asks and placed elements counting windows have of it now.
    pub demand: Vec<String>,
    /// The windows that have them, as `namespace` or `namespace@output`.
    pub demanded_by: Vec<String>,
    /// Time the UI thread spent applying this global's updates to the windows (recording them,
    /// then filling the global in every window), since start, in microseconds.
    pub apply_us: u64,
    /// The longest single apply.
    pub apply_max_us: u64,
    /// Whether the service is started; false when it failed to start (no display, no bus) and
    /// is tried again at the next load.
    pub running: bool,
    /// Whether the loaded config imports the global. A service stays running after a reload
    /// that drops its import.
    pub wanted: bool,
    /// Time since the availability last changed; `None` if it never did.
    pub since_ms_ago: Option<u64>,
    /// How many runs failed, each restarted or waiting to restart.
    pub restarts: u32,
    /// The last failure's error with its source chain, which stays after the service recovers;
    /// empty if none failed.
    pub last_error: String,
    /// What it waits for while it isn't available, in words; empty while it is.
    pub waiting_for: String,
}

/// What a service's tasks and blocking jobs cost, counted by `atria-core` (docs/performance.md,
/// "Built-in stats"). Everything is since start; a client takes the difference of two answers for
/// a rate. Times are in microseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    /// The service's name in log lines (`system`), or the label of work no service started
    /// (`icons`, `other`).
    pub name: String,
    /// The globals the service fills, as the services list names them.
    pub globals: Vec<String>,
    /// Polls of the service's own futures on the services thread: one per wakeup that ran its code.
    pub polls: u64,
    /// Wall time inside those polls: the service's CPU on the services thread, plus any preemption.
    /// Tasks it spawned itself aren't included.
    pub poll_us: u64,
    /// The longest single poll.
    pub poll_max_us: u64,
    /// Blocking jobs it ran, finished.
    pub jobs: u64,
    /// Their wall time, total.
    pub job_wall_us: u64,
    /// The longest job's wall time.
    pub job_wall_max_us: u64,
    /// Their CPU time, kernel time included, total.
    pub job_cpu_us: u64,
    /// The most CPU one job took.
    pub job_cpu_max_us: u64,
    /// How often each of its handlers, work items and kinds of events ran, in the order they
    /// first did.
    pub parts: Vec<Part>,
}

/// How often one handler, work item or kind of event of a service ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Part {
    /// Its static name: an action's type, a work item's name, a protocol's.
    pub name: String,
    /// How often it ran to its end.
    pub runs: u64,
}

/// Which kind of program a [`Helper`] row counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HelperKind {
    /// The command of a `Source`.
    #[default]
    Source,
    /// The program of a script global.
    Script,
    /// The commands of `Exec.run`, all calls in one row.
    Exec,
}

impl HelperKind {
    /// The kind as `msg stats` and the JSON write it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Script => "script",
            Self::Exec => "exec",
        }
    }
}

/// What a program the config runs cost, counted by `atria-core` (docs/performance.md, "Built-in
/// stats"). Everything is since the row started; a client takes the difference of two answers
/// for a rate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Helper {
    /// A source's command, cut to about 40 characters; a script's global; `Exec.run`.
    pub name: String,
    /// What kind of program it is.
    pub kind: HelperKind,
    /// Processes started.
    pub runs: u64,
    /// Processes started and not yet reaped.
    pub running: u64,
    /// Lines the followed processes printed, and one for each run that printed.
    pub lines: u64,
    /// CPU time in microseconds, user and system: the finished runs' with the processes they
    /// waited for, and the running ones' now. A run killed at its time limit isn't counted.
    pub cpu_us: u64,
}

/// A cache the shell keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    /// What it caches.
    pub name: String,
    /// Entries in it.
    pub entries: u64,
    /// Decoded bytes it holds; `None` where that isn't counted.
    pub bytes: Option<u64>,
}

/// Why the service behind a global runs or doesn't, and what its work is: what
/// [`Request::Why`](crate::Request::Why) asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Why {
    /// The global asked about.
    pub global: String,
    /// The service behind it, by its name in the logs.
    pub service: String,
    /// Whether the service runs.
    pub running: bool,
    /// Why it runs or doesn't, in words: a loaded window references the global, the runtime
    /// needs it, or neither.
    pub reason: String,
    /// The loaded window definitions that reference the global, by their names in the config.
    pub referenced_by: Vec<String>,
    /// What each counting window does with the global: shown windows, and `Logic` windows.
    pub windows: Vec<WhyWindow>,
    /// The service's work items that run, as the service describes them; the work is shared by
    /// all of the service's globals.
    pub work: Vec<WorkItem>,
}

/// What one counting window does with a global.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhyWindow {
    /// The window, as `namespace` or `namespace@output`.
    pub window: String,
    /// The properties its bindings read that the service hears of.
    pub reads: Vec<String>,
    /// What its bindings ask: a rate ask or a query with its arguments, `traffic("wlan0")`.
    pub asks: Vec<String>,
    /// The activity elements it places, with their parameters.
    pub places: Vec<String>,
}

/// One work item of a service.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkItem {
    /// The item as the service describes it: `name`, `name[key](…)` or `name(at)`.
    pub item: String,
    /// `running`, `starting`, or `backing off` after a failure.
    pub state: String,
}

#[cfg(test)]
mod compile_heap_tests {
    use super::*;

    fn mark(in_use: u64) -> Mark {
        Mark {
            heap: Heap { in_use, free: 0 },
            rss_anon: 0,
        }
    }

    #[test]
    fn two_stages_add_their_own_growth_and_not_the_windows_between() {
        let mut config = Config::default();
        config.add_compile_heap(&mark(1_000), &mark(3_000));
        // the first stage's windows took the heap to 9_000 before the second compile
        config.add_compile_heap(&mark(9_000), &mark(9_500));
        assert_eq!(config.compile_heap, 2_500);
        // a trim that freed more than the compile added is no growth
        config.add_compile_heap(&mark(9_500), &mark(9_000));
        assert_eq!(config.compile_heap, 2_500);
    }
}
