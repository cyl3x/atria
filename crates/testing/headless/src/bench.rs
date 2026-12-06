//! `headless bench`: the end-to-end shell as a whole test, run for numbers (docs/testing.md,
//! "Benchmark"). It starts a session of its own, makes five runs of shells against the fakes and
//! reads their `msg stats`, the kernel's counters and the Wayland trace, then reports, compares
//! with a baseline and checks the budgets' gates.

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::error::Error;
use crate::latency::{Kind, Trigger, latencies};
use crate::lifecycle::{Gpu, StartOptions};
use crate::measure::{
    IdleWindow, Pace, Process, bar_first_frame_ms, config_compile_ms, driver_pss, epoch_secs,
    epoch_us, idle_window, say, thread_counters,
};
use crate::report::{self, Inputs, Reading};
use crate::session::Session;

/// Rounds of interactions by default: the growth gate is the lower median of the slopes between
/// the readings after the first round's (`report::growth_per_round`), and that is only as steady
/// as the allocator's flips of a few MB are averaged out by the number of readings.
pub const DEFAULT_ROUNDS: usize = 10;
/// Ten reloads: the first settles, and the growth compares the lowest of the next four readings
/// with the lowest of the last four.
const RELOADS: usize = 10;
/// The dock's tooltip waits this long for the hover.
const TIP_DELAY_US: i64 = 500_000;
const PROC: &str = "/proc";

/// What `headless bench` takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchOptions {
    /// Render the session's sway on a render node and the shell with `ATRIA_RENDERER=gpu`.
    pub gpu: bool,
    /// Where the report goes (`<session>/bench.json` without).
    pub json: Option<PathBuf>,
    /// Seconds of each idle window.
    pub idle: u64,
    pub rounds: usize,
    pub budgets: Option<PathBuf>,
    pub baseline: Option<PathBuf>,
    /// The shell's binary (`release/atria` under `CARGO_TARGET_DIR`, else the checkout's `target`,
    /// without).
    pub bin: Option<PathBuf>,
    /// The end-to-end shell's config directory.
    pub shell: Option<PathBuf>,
    /// The dock config.
    pub dock: Option<PathBuf>,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            gpu: false,
            json: None,
            idle: 50,
            rounds: DEFAULT_ROUNDS,
            budgets: None,
            baseline: None,
            bin: None,
            shell: None,
            dock: None,
        }
    }
}

impl BenchOptions {
    /// The options of the command line.
    pub fn parse(args: &[OsString]) -> Result<Self, Error> {
        let mut options = Self::default();
        let mut words = args.iter();
        while let Some(word) = words.next() {
            let word = word.to_string_lossy();
            let mut value = |what: &str| {
                words
                    .next()
                    .ok_or_else(|| Error::invalid(format!("bench: {word} needs {what}")))
            };
            match &*word {
                "--gpu" => options.gpu = true,
                "--json" => options.json = Some(PathBuf::from(value("a file")?)),
                "--idle" => {
                    let seconds = value("seconds")?.to_string_lossy().into_owned();
                    options.idle = seconds.parse().map_err(|_error| {
                        Error::invalid(format!("bench: --idle needs seconds, not {seconds}"))
                    })?;
                }
                "--rounds" => {
                    let count = value("a count")?.to_string_lossy().into_owned();
                    options.rounds = count.parse().map_err(|_error| {
                        Error::invalid(format!("bench: --rounds needs a count, not {count}"))
                    })?;
                }
                "--budgets" => options.budgets = Some(PathBuf::from(value("a file")?)),
                "--baseline" => options.baseline = Some(PathBuf::from(value("a file")?)),
                "--bin" => options.bin = Some(PathBuf::from(value("a path")?)),
                "--shell" => options.shell = Some(PathBuf::from(value("a directory")?)),
                "--dock" => options.dock = Some(PathBuf::from(value("a directory")?)),
                other => return Err(Error::invalid(format!("bench: unknown option {other}"))),
            }
        }
        if options.rounds < 3 {
            return Err(Error::invalid(
                "bench: --rounds needs at least 3, the growth gate takes the lower median of the slopes between the readings after the first",
            ));
        }
        Ok(options)
    }
}

/// The checkout the command runs in: git's top level, else the current directory.
fn checkout() -> PathBuf {
    Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || PathBuf::from("."),
            |output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()),
        )
}

fn read(path: &Path) -> Result<String, Error> {
    fs::read_to_string(path).map_err(|error| Error::io(path.display().to_string(), error))
}

fn read_json(path: &Path) -> Result<Value, Error> {
    serde_json::from_str(&read(path)?)
        .map_err(|error| Error::invalid(format!("{}: {error}", path.display())))
}

fn write(path: &Path, text: &str) -> Result<(), Error> {
    fs::write(path, text).map_err(|error| Error::io(path.display().to_string(), error))
}

/// Thread names that belong to Mesa, not to us: llvmpipe's rasterizers, and the driver, shader
/// and disk cache threads, which take the process's name cut to the kernel's 15 characters.
fn mesa_thread(name: &str) -> bool {
    name.strip_prefix("llvmpipe-").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    }) || name == "atria"
        || name.starts_with("atria:")
}

/// A shell of the bench: the process, and when it started.
struct Shell {
    process: Process,
    started: u64,
}

impl Shell {
    fn pid(&self) -> u32 {
        self.process.pid
    }
}

/// `pw-cli`, which takes the volume changes of the interactions on its standard input.
struct Pw {
    child: Child,
}

impl Pw {
    fn send(&mut self, line: &str) -> Result<(), Error> {
        use std::io::Write as _;
        let stdin = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| Error::invalid("pw-cli has no input"))?;
        writeln!(stdin, "{line}").map_err(|error| Error::io("pw-cli", error))
    }

    fn quit(mut self) {
        drop(self.send("quit"));
        drop(self.child.wait());
    }
}

impl Drop for Pw {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            drop(self.child.kill());
        }
        drop(self.child.wait());
    }
}

struct Bench<'a> {
    session: &'a Session,
    bin: PathBuf,
    /// The shell draws with the GPU renderer (`ATRIA_RENDERER=gpu`), not the default software one.
    gpu: bool,
    pace: Pace,
    err: &'a mut dyn Write,
}

impl Bench<'_> {
    fn log(&self, name: &str) -> PathBuf {
        self.session.dir().join("log").join(format!("{name}.log"))
    }

    /// A shell on `config`, with `env` in its environment, at its first frame. glibc is held to
    /// two malloc arenas, so the heap doesn't follow the machine's core count.
    fn start_shell(
        &mut self,
        config: &Path,
        label: &str,
        env: &[(&str, &str)],
    ) -> Result<Shell, Error> {
        let mut command = self.session.command(&self.bin)?;
        command
            .arg("--config")
            .arg(config)
            .env("ATRIA_RENDERER", if self.gpu { "gpu" } else { "software" })
            .env("MALLOC_ARENA_MAX", "2")
            .envs(env.iter().copied());
        let started = epoch_secs();
        let mut process = Process::start(command, &self.log(label))?;
        process.wait_for_line("first frame", &self.pace)?;
        Ok(Shell { process, started })
    }

    /// Waits for the second compile of a config that starts in two steps: its hidden windows
    /// compile after the first frame, which a loaded machine stretches into the idle window.
    fn second_compile(&self, shell: &Shell) -> Result<(), Error> {
        for _ in 0..100 {
            if shell.process.log_text().matches("config compiled").count() >= 2 {
                break;
            }
            self.pace.secs(0.1)?;
        }
        Ok(())
    }

    /// Runs `command` to its end with its output dropped; a failure is the run's to read in the
    /// numbers.
    fn quiet(mut command: Command) {
        drop(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        );
    }

    /// `atria msg ARGS`, ready to run: made before a trigger's time is noted, since making a
    /// command asks the compositor whether it answers.
    fn msg_command(&self, args: &[&str]) -> Result<Command, Error> {
        let mut command = self.session.command(&self.bin)?;
        command.arg("msg").args(args);
        Ok(command)
    }

    fn msg(&self, args: &[&str]) -> Result<(), Error> {
        Self::quiet(self.msg_command(args)?);
        Ok(())
    }

    /// The shell's numbers as one JSON value (docs/guide/how-to/find-what-costs.md, "Find what costs").
    fn stats(&self) -> Result<Value, Error> {
        let mut command = self.session.command(&self.bin)?;
        let output = command
            .args(["msg", "stats", "--json"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| Error::io("atria msg stats", error))?;
        serde_json::from_slice(&output.stdout).map_err(|error| {
            Error::invalid(format!(
                "atria msg stats --json: {error}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        })
    }

    /// The stats of the read with the median heap in use of three, a second apart: one read of
    /// the heap moves by a few hundred kB between reads.
    fn settled_stats(&self, pid: u32) -> Result<Value, Error> {
        let mut reads = Vec::new();
        for read in 0..3 {
            reads.push(self.stats()?);
            if read < 2 {
                self.pace.secs(1.0)?;
            }
        }
        reads.sort_by(|a, b| {
            let heap = |stats: &Value| {
                stats
                    .pointer("/process/heap/in_use")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
            };
            heap(a).total_cmp(&heap(b))
        });
        let mut median = reads
            .into_iter()
            .nth(1)
            .ok_or_else(|| Error::invalid("no stats read"))?;
        let driver = driver_pss(Path::new(PROC), pid) * 1024;
        if let Some(memory) = median
            .pointer_mut("/process/memory")
            .and_then(Value::as_object_mut)
        {
            memory.insert("pss_driver".to_owned(), Value::from(driver));
        }
        Ok(median)
    }

    /// What the shell's own counters say about the services that woke, to stderr.
    fn sample(&mut self) -> Result<(), Error> {
        let mut command = self.session.command(&self.bin)?;
        let output = command
            .args(["msg", "stats", "--sample", "10"])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| Error::io("atria msg stats", error))?;
        for bytes in [&output.stdout, &output.stderr] {
            self.err
                .write_all(bytes)
                .map_err(|error| Error::io("output", error))?;
        }
        Ok(())
    }

    fn idle(&self, shell: &Shell, seconds: u64) -> Result<IdleWindow, Error> {
        idle_window(
            Path::new(PROC),
            shell.pid(),
            seconds,
            Some(shell.started),
            &self.pace,
        )
    }

    fn input(&self, steps: &[&str]) -> Result<(), Error> {
        let mut command = self.session.command("headless-input")?;
        command.args(steps);
        Self::quiet(command);
        Ok(())
    }

    /// `pw-cli`, and the node of the null sink whose volume the interactions change.
    fn pw(&self) -> Result<(Pw, u64), Error> {
        let mut dump = self.session.command("pw-dump")?;
        let output = dump
            .stdin(Stdio::null())
            .output()
            .map_err(|error| Error::io("pw-dump", error))?;
        let nodes: Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| Error::invalid(format!("pw-dump: {error}")))?;
        let sink = nodes
            .as_array()
            .into_iter()
            .flatten()
            .find(|node| {
                node.pointer("/info/props/node.name")
                    .and_then(Value::as_str)
                    == Some("atria-null-sink")
            })
            .and_then(|node| node.get("id")?.as_u64())
            .ok_or_else(|| Error::invalid("pw-dump: no atria-null-sink node"))?;
        let mut command = self.session.command("pw-cli")?;
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| Error::io("pw-cli", error))?;
        self.pace.secs(0.5)?;
        Ok((Pw { child }, sink))
    }

    /// One round of every interaction of the dock config, each with its trigger time noted.
    fn interaction_round(
        &self,
        pw: &mut Pw,
        sink: u64,
        volume: &str,
        triggers: &mut Vec<Trigger>,
    ) -> Result<(), Error> {
        // the commands of the timed triggers are made first: making one asks the compositor
        let mut notify = self.session.command("dbus-send")?;
        notify.args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications.Notify",
            "string:bench",
            "uint32:0",
            "string:",
            "string:title",
            "string:body",
            "array:string:",
            "dict:string:variant:",
            "int32:1000",
        ]);
        let centre = [
            self.msg_command(&["call", "notifications"])?,
            self.msg_command(&["call", "notifications"])?,
        ];
        let mut note = |label: &str, kind: Kind, arg: &str| {
            triggers.push(Trigger {
                label: label.to_owned(),
                kind,
                hint_us: epoch_us(),
                arg: arg.to_owned(),
            });
        };
        note("osd", Kind::Time, "-");
        pw.send(&format!(
            "s {sink} Props {{ channelVolumes: [{volume}, {volume}] }}"
        ))?;
        self.pace.secs(2.2)?;
        note("notification", Kind::Time, "-");
        // a call that expects no reply is dropped by the notification server
        Self::quiet(notify);
        self.pace.secs(2.0)?;
        note("centre", Kind::Time, "-");
        for command in centre {
            Self::quiet(command);
            self.pace.secs(0.8)?;
        }
        note("panel", Kind::Press, "-");
        self.input(&[
            "move", "960", "400", "sleep", "0.3", "move", "60", "1060", "click", "sleep", "0.6",
            "move", "960", "400", "click", "sleep", "0.3",
        ])?;
        // the dock's tooltip waits tip_delay for the hover
        note("tooltip", Kind::Enter, "195");
        self.input(&[
            "move", "960", "400", "sleep", "0.3", "move", "195", "1060", "sleep", "1.2", "move",
            "960", "400", "sleep", "0.3",
        ])
    }

    /// A command for the compositor; a refusal shows in the numbers.
    fn swaymsg(&self, args: &[&str]) {
        if let Ok(mut command) = self.session.command("swaymsg") {
            command.arg("-q").args(args);
            Self::quiet(command);
        }
    }

    fn say_if_woken(&mut self, window: &IdleWindow, what: &str) -> Result<(), Error> {
        if window.wakeups > 0 {
            say(self.err, what)?;
            self.sample()?;
        }
        Ok(())
    }

    /// Run 0, thrown away: a round of the interactions fills Mesa's shader cache, which a sandbox
    /// starts without; cold, the GPU driver compiles every shader a window first draws (250 to 550 ms
    /// a window), and the runs below would time that instead of the shell.
    fn warm_up(&mut self, dock: &Path) -> Result<(), Error> {
        let warm_up = self.start_shell(dock, "bench-warm-up", &[])?;
        self.pace.secs(3.0)?;
        let (mut pw, sink) = self.pw()?;
        // run 2's first round sets 0.5: a different volume, so its OSD shows
        self.interaction_round(&mut pw, sink, "0.4", &mut Vec::new())?;
        pw.quit();
        warm_up.process.stop();
        Ok(())
    }

    /// Run 1: the example shell, undisturbed, for the idle window and the settled numbers.
    fn idle_run(&mut self, shell_dir: &Path, idle: u64) -> Result<IdleRun, Error> {
        let mut shell = self.start_shell(shell_dir, "bench-idle", &[])?;
        // start_shell returns on the first window's first frame, which a loaded machine may draw
        // well before the bar's
        shell
            .process
            .wait_for_line("first frame window=\"Bar\"", &self.pace)?;
        let text = shell.process.log_text();
        let first_frame = bar_first_frame_ms(&text);
        let compile = config_compile_ms(&text);
        // a config that starts in two steps compiles its hidden windows after the first frame
        self.second_compile(&shell)?;
        // start-up animations and the OSD's settling second
        self.pace.secs(3.0)?;
        // the memory numbers are of the shell as it started: the gates' limits were set before any
        // window had been shown, and showing one adds its buffers
        let settled = self.settled_stats(shell.pid())?;
        // a focused text field in a hidden window blinks its cursor, two wakeups a second: open
        // and close the windows that have one, so that the idle window sees what they leave behind
        for window in ["calculator", "launcher", "applications"] {
            self.msg(&["call", window])?;
            self.pace.secs(0.7)?;
            self.msg(&["hide", &format!("atria-{window}")])?;
            self.pace.secs(0.7)?;
        }
        self.pace.secs(3.0)?;
        let idle = self.idle(&shell, idle)?;
        // threads say that something woke, the shell's own counters say which service
        self.say_if_woken(&idle, "idle wakeups, by service:")?;
        // the windows once the text windows were shown and hidden again; the threads after the
        // idle window, when the blocking pool's threads of the start and the opens have ended
        let after = self.stats()?;
        let pid = shell.pid();
        let threads: Vec<String> = thread_counters(Path::new(PROC), pid)
            .into_iter()
            .filter(|thread| thread.tid == pid || !mesa_thread(&thread.name))
            .map(|thread| thread.name)
            .collect();
        // an open widget keeps a useful rate and the shell rests once it closes
        // (docs/performance.md): the panel's system tab samples every 2 s while it shows, and
        // nothing after the hide
        self.msg(&["call", "panel", "system"])?;
        self.pace.secs(3.0)?;
        let panel_open = self.idle(&shell, 10)?;
        self.msg(&["hide", "atria-panel"])?;
        self.pace.secs(3.0)?;
        let panel_closed = self.idle(&shell, 10)?;
        self.say_if_woken(&panel_closed, "wakeups after the panel hides, by service:")?;
        // what the text windows and the panel held on the GPU went back when they hid
        let rested = self.stats()?;
        shell.process.stop();
        Ok(IdleRun {
            first_frame,
            compile,
            settled,
            idle,
            after,
            threads,
            panel_open,
            panel_closed,
            rested,
        })
    }

    /// Run 2: the dock config with a Wayland trace, for latencies and growth over repeated opens.
    fn interaction_run(
        &mut self,
        dock: &Path,
        rounds: usize,
    ) -> Result<(Vec<Reading>, Value), Error> {
        let shell = self.start_shell(dock, "bench-interactions", &[("WAYLAND_DEBUG", "1")])?;
        self.pace.secs(3.0)?;
        let (mut pw, sink) = self.pw()?;
        let mut triggers = Vec::new();
        let mut readings = Vec::new();
        for round in 1..=rounds {
            let volume = if round % 2 == 1 { "0.5" } else { "0.4" };
            self.interaction_round(&mut pw, sink, volume, &mut triggers)?;
            readings.push(Reading::of(&self.stats()?));
        }
        pw.quit();
        let log = shell.process.log_text();
        shell.process.stop();
        let found = latencies(&log, &triggers);
        // a trace whose stamps the parser can't read gives no latency at all, and no gate would say so
        if !found.is_empty() && found.iter().all(|(_, us)| *us < 0) {
            return Err(Error::invalid(
                "bench: no trigger got a latency: the shell's WAYLAND_DEBUG trace has no stamps or buffers that latency.rs reads",
            ));
        }
        Ok((readings, report::latency_report(&found, TIP_DELAY_US)))
    }

    /// Run 3: the example shell on two outputs, scale 2 and 1: a window per output, each with its
    /// own buffers and globals, which a single output's numbers don't show.
    fn two_output_run(
        &mut self,
        shell_dir: &Path,
        idle: u64,
    ) -> Result<(Value, IdleWindow), Error> {
        self.swaymsg(&["output", "HEADLESS-1", "scale", "2"]);
        self.swaymsg(&["create_output"]);
        self.swaymsg(&["output", "HEADLESS-2", "scale", "1"]);
        let shell = self.start_shell(shell_dir, "bench-two-outputs", &[])?;
        self.second_compile(&shell)?;
        self.pace.secs(3.0)?;
        let settled = self.settled_stats(shell.pid())?;
        let window = self.idle(&shell, idle)?;
        if window.wakeups > 0 {
            say(self.err, "idle wakeups on two outputs, by thread:")?;
            for thread in window
                .to_value()
                .get("threads")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                say(self.err, thread)?;
            }
            self.sample()?;
        }
        shell.process.stop();
        self.swaymsg(&["output", "HEADLESS-2", "unplug"]);
        self.swaymsg(&["output", "HEADLESS-1", "scale", "1"]);
        Ok((settled, window))
    }

    /// Run 4: the example shell reloaded `RELOADS` times. A reload compiles the config again and
    /// replaces every window, so what it leaves behind (old windows, the compiler's heap, threads)
    /// shows as growth from one reload to the next, read like the growth of the opens.
    fn reload_run(&mut self, shell_dir: &Path) -> Result<Vec<Reading>, Error> {
        let shell = self.start_shell(shell_dir, "bench-reload", &[])?;
        self.second_compile(&shell)?;
        self.pace.secs(3.0)?;
        let mut readings = Vec::new();
        for _ in 0..RELOADS {
            self.msg(&["reload"])?;
            self.pace.secs(3.0)?;
            readings.push(Reading::of(&self.stats()?));
        }
        shell.process.stop();
        Ok(readings)
    }

    /// The five runs, and the report they make.
    fn runs(
        &mut self,
        options: &BenchOptions,
        shell_dir: &Path,
        dock: &Path,
    ) -> Result<Value, Error> {
        self.warm_up(dock)?;
        let idle = self.idle_run(shell_dir, options.idle)?;
        let (rounds, latency) = self.interaction_run(dock, options.rounds)?;
        let (two, two_idle) = self.two_output_run(shell_dir, options.idle)?;
        let reloads = self.reload_run(shell_dir)?;
        // the helpers next to the shell's binary; a build without them leaves the number out
        let beside = |name: &str| self.bin.parent().map(|dir| dir.join(name));
        Ok(report::build(&Inputs {
            renderer: if options.gpu { "gpu" } else { "software" },
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            first_frame_ms: idle.first_frame,
            compile_ms: idle.compile,
            settled: idle.settled,
            after: idle.after,
            idle: idle.idle.to_value(),
            threads: idle.threads,
            rounds,
            reloads,
            latency,
            binary_bytes: loaded_size(&self.bin).unwrap_or(0),
            pinentry_bytes: beside("pinentry-atria").and_then(|path| loaded_size(&path)),
            lock_auth_bytes: beside("atria-lock-auth").and_then(|path| loaded_size(&path)),
            panel_open: idle.panel_open.to_value(),
            panel_closed: idle.panel_closed.to_value(),
            two,
            two_idle: two_idle.to_value(),
            rested: idle.rested,
        }))
    }
}

/// What the undisturbed shell's run read.
struct IdleRun {
    first_frame: Option<u64>,
    compile: Option<u64>,
    settled: Value,
    idle: IdleWindow,
    after: Value,
    threads: Vec<String>,
    panel_open: IdleWindow,
    panel_closed: IdleWindow,
    rested: Value,
}

/// `headless bench` in the session `session`: starts it, runs, writes the report and stops it.
/// `Ok(false)` when a gate of the budgets failed.
pub fn bench(
    session: &Session,
    options: &BenchOptions,
    cancel: Option<Arc<AtomicBool>>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool, Error> {
    let root = checkout();
    let bin = options.bin.clone().unwrap_or_else(|| {
        std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| root.join("target"), PathBuf::from)
            .join("release/atria")
    });
    let shell_dir = options
        .shell
        .clone()
        .unwrap_or_else(|| root.join("tests/e2e-shell"));
    let dock = options
        .dock
        .clone()
        .unwrap_or_else(|| root.join("tests/configs/bench"));
    if !bin.is_file() {
        return Err(Error::invalid(format!(
            "bench: no binary at {}, build with cargo build --release or pass --bin",
            bin.display()
        )));
    }
    let bin =
        fs::canonicalize(&bin).map_err(|error| Error::io(bin.display().to_string(), error))?;
    let budgets = options.budgets.as_deref().map(read_json).transpose()?;
    let baseline = options.baseline.as_deref().map(read_json).transpose()?;

    let mut start = StartOptions {
        cancel: cancel.clone(),
        ..StartOptions::default()
    };
    if options.gpu {
        start.gpu = Some(Gpu::First);
    }
    let pruned = session.start(&start)?;
    if !pruned.is_empty() {
        say(err, crate::sessions::pruned_note(&pruned))?;
    }
    let ran = run(session, options, &bin, (&shell_dir, &dock), cancel, err);
    let stopped = session.stop();
    let report = ran?;
    stopped?;
    finish(
        session,
        options,
        &report,
        budgets.as_ref(),
        baseline.as_ref(),
        out,
    )
}

/// The runs in the started session.
fn run(
    session: &Session,
    options: &BenchOptions,
    bin: &Path,
    (shell_dir, dock): (&Path, &Path),
    cancel: Option<Arc<AtomicBool>>,
    err: &mut dyn Write,
) -> Result<Value, Error> {
    // the battery would drain once a minute, a data change the idle window must not see
    session.fakes_with(None, None, &[("HEADLESS_FAKES_STILL", "1")])?;
    let mut bench = Bench {
        session,
        bin: bin.to_path_buf(),
        gpu: options.gpu,
        pace: Pace::new(cancel),
        err,
    };
    bench.runs(options, shell_dir, dock)
}

/// Writes the report, prints it and the comparison, and checks the gates.
fn finish(
    session: &Session,
    options: &BenchOptions,
    report: &Value,
    budgets: Option<&Value>,
    baseline: Option<&Value>,
    out: &mut dyn Write,
) -> Result<bool, Error> {
    let json = options
        .json
        .clone()
        .unwrap_or_else(|| session.dir().join("bench.json"));
    let text = serde_json::to_string_pretty(report)
        .map_err(|error| Error::invalid(format!("the report: {error}")))?;
    write(&json, &format!("{text}\n"))?;
    for line in report::summary(report) {
        say(out, line)?;
    }
    say(out, format!("report: {}", json.display()))?;
    let beside = |suffix: &str| {
        let mut name = json.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    if let Some(baseline) = baseline {
        let lines = report::compare_baseline(report, baseline);
        for line in &lines {
            say(out, line)?;
        }
        write(&beside(".compare"), &lines_text(&lines))?;
    }
    let mut passed = true;
    if let Some(budgets) = budgets {
        let gates = report::gates(report, budgets);
        let lines: Vec<String> = gates.iter().map(|gate| gate.line.clone()).collect();
        for line in &lines {
            say(out, line)?;
        }
        write(&beside(".gates"), &lines_text(&lines))?;
        passed = gates.iter().all(|gate| gate.ok);
    }
    Ok(passed)
}

fn lines_text(lines: &[String]) -> String {
    lines.iter().fold(String::new(), |mut text, line| {
        text.push_str(line);
        text.push('\n');
        text
    })
}

/// What the loader maps from the file: the sum of the `PT_LOAD` segments' file sizes, the same
/// for a stripped and an unstripped build. `None` for a missing file or one that is not an ELF64
/// little-endian.
fn loaded_size(path: &Path) -> Option<u64> {
    loaded_bytes(&mut fs::File::open(path).ok()?)
}

const ELF_HEADER: usize = 64;
const PROGRAM_HEADER_MIN: usize = 0x28;
/// An ELF's program table is a few dozen entries; a larger one is not read.
const PROGRAM_TABLE_MAX: usize = 64 * 1024;
const PT_LOAD: u32 = 1;

fn loaded_bytes(file: &mut (impl Read + Seek)) -> Option<u64> {
    let mut header = [0; ELF_HEADER];
    file.read_exact(&mut header).ok()?;
    // magic, then ELFCLASS64 and ELFDATA2LSB
    if header.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let table_at = u64::from_le_bytes(header.get(0x20..0x28)?.try_into().ok()?);
    let entry = usize::from(u16::from_le_bytes(header.get(0x36..0x38)?.try_into().ok()?));
    let count = usize::from(u16::from_le_bytes(header.get(0x38..0x3a)?.try_into().ok()?));
    let table_len = entry
        .checked_mul(count)
        .filter(|len| *len <= PROGRAM_TABLE_MAX)?;
    if entry < PROGRAM_HEADER_MIN {
        return None;
    }
    file.seek(SeekFrom::Start(table_at)).ok()?;
    let mut table = vec![0; table_len];
    file.read_exact(&mut table).ok()?;
    table
        .chunks_exact(entry)
        .filter(|segment| {
            segment
                .get(..4)
                .and_then(|kind| kind.try_into().ok())
                .is_some_and(|kind| u32::from_le_bytes(kind) == PT_LOAD)
        })
        .try_fold(0u64, |sum, segment| {
            let size = u64::from_le_bytes(segment.get(0x20..0x28)?.try_into().ok()?);
            sum.checked_add(size)
        })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// An ELF64 header and program headers of the given `(type, file size)`.
    fn elf(segments: &[(u32, u64)]) -> Vec<u8> {
        let mut file = vec![0; 64];
        file[..6].copy_from_slice(b"\x7fELF\x02\x01");
        file[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
        file[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        file[0x38..0x3a].copy_from_slice(&u16::try_from(segments.len()).unwrap().to_le_bytes());
        for (kind, size) in segments {
            let mut header = [0; 56];
            header[..4].copy_from_slice(&kind.to_le_bytes());
            header[0x20..0x28].copy_from_slice(&size.to_le_bytes());
            file.extend_from_slice(&header);
        }
        file
    }

    #[test]
    fn the_loaded_size_sums_the_load_segments() {
        let file = elf(&[(1, 1000), (6, 56), (1, 234), (7, 99)]);
        assert_eq!(loaded_bytes(&mut Cursor::new(file)), Some(1234));
    }

    #[test]
    fn a_file_without_a_whole_elf64_header_and_table_has_no_loaded_size() {
        let file = elf(&[(1, 1000), (1, 234)]);
        let mut big_endian = file.clone();
        big_endian[5] = 2;
        let mut huge_table = file.clone();
        huge_table[0x36..0x3a].copy_from_slice(&[0xff; 4]);
        let mut cases = vec![vec![b'a'; 4096], big_endian, huge_table];
        cases.extend([0, 10, 63, 64, 100, file.len() - 1].map(|len| file[..len].to_vec()));
        for case in cases {
            let len = case.len();
            assert_eq!(loaded_bytes(&mut Cursor::new(case)), None, "{len} bytes");
        }
    }

    #[test]
    fn the_test_binary_loads_less_than_its_file_holds() {
        let exe = std::env::current_exe().expect("exe");
        let file = fs::metadata(&exe).expect("metadata").len();
        let loaded = loaded_size(&exe).expect("loaded size");
        assert!(loaded > 0 && loaded < file, "{loaded} of {file}");
        assert_eq!(loaded_size(&exe.join("missing")), None);
    }

    fn words(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_options_default_to_a_local_run() {
        let options = BenchOptions::parse(&[]).expect("options");
        assert_eq!(options, BenchOptions::default());
        assert_eq!(options.idle, 50);
        assert_eq!(options.rounds, DEFAULT_ROUNDS);
    }

    #[test]
    fn every_option_is_read() {
        let options = BenchOptions::parse(&words(&[
            "--gpu",
            "--json",
            "r.json",
            "--idle",
            "30",
            "--rounds",
            "7",
            "--budgets",
            "b.json",
            "--baseline",
            "base.json",
            "--bin",
            "/x/atria",
            "--shell",
            "/s",
            "--dock",
            "/d",
        ]))
        .expect("options");
        assert!(options.gpu);
        assert_eq!(options.json, Some(PathBuf::from("r.json")));
        assert_eq!((options.idle, options.rounds), (30, 7));
        assert_eq!(options.budgets, Some(PathBuf::from("b.json")));
        assert_eq!(options.baseline, Some(PathBuf::from("base.json")));
        assert_eq!(options.bin, Some(PathBuf::from("/x/atria")));
        assert_eq!(options.shell, Some(PathBuf::from("/s")));
        assert_eq!(options.dock, Some(PathBuf::from("/d")));
    }

    #[test]
    fn what_is_wrong_is_said() {
        let message = |list: &[&str]| {
            BenchOptions::parse(&words(list))
                .expect_err("an error")
                .to_string()
        };
        assert_eq!(message(&["--fast"]), "bench: unknown option --fast");
        assert_eq!(message(&["--idle"]), "bench: --idle needs seconds");
        assert_eq!(
            message(&["--idle", "x"]),
            "bench: --idle needs seconds, not x"
        );
        assert_eq!(message(&["--json"]), "bench: --json needs a file");
        assert!(message(&["--rounds", "2"]).starts_with("bench: --rounds needs at least 3"));
        assert_eq!(
            message(&["--rounds", "-1"]),
            "bench: --rounds needs a count, not -1"
        );
    }

    #[test]
    fn mesa_threads_are_not_ours() {
        for mesa in [
            "llvmpipe-0",
            "llvmpipe-12",
            "atria",
            "atria:cs0",
            "atria:disk$0",
        ] {
            assert!(mesa_thread(mesa), "{mesa}");
        }
        for ours in [
            "services",
            "services-blocki",
            "lock-marker",
            "llvmpipe-",
            "llvmpipe-x",
            "pipewire",
            "atria2",
        ] {
            assert!(!mesa_thread(ours), "{ours}");
        }
    }

    #[test]
    fn a_missing_binary_is_said_before_a_session_starts() {
        let root = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t").expect("session");
        let options = BenchOptions {
            bin: Some(root.path().join("no-atria")),
            ..BenchOptions::default()
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let error = bench(&session, &options, None, &mut out, &mut err).expect_err("no binary");
        assert!(
            error.to_string().starts_with("bench: no binary at "),
            "{error}"
        );
        assert!(!session.dir().exists());
    }

    #[test]
    fn the_report_files_sit_beside_the_json() {
        let root = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t").expect("session");
        let json = root.path().join("r.json");
        let options = BenchOptions {
            json: Some(json.clone()),
            ..BenchOptions::default()
        };
        let report = serde_json::json!({ "renderer": "software", "idle": { "wakeups": 3 } });
        let budgets = serde_json::json!({ "common": { "idle_wakeups_max": 0 } });
        let mut out = Vec::new();
        let passed = finish(
            &session,
            &options,
            &report,
            Some(&budgets),
            Some(&report),
            &mut out,
        )
        .expect("finish");
        assert!(!passed);
        let text = String::from_utf8(out).expect("text");
        assert!(text.contains("report: "), "{text}");
        assert!(
            text.contains(
                "FAIL idle wakeups after opening and closing the text windows: 3 (limit 0)"
            )
        );
        let gates = fs::read_to_string(root.path().join("r.json.gates")).expect("gates");
        assert!(gates.starts_with("FAIL idle wakeups"), "{gates}");
        assert!(root.path().join("r.json.compare").is_file());
        let written: Value = read_json(&json).expect("json");
        assert_eq!(written, report);
    }
}
