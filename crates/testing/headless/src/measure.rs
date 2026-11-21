//! The numbers of docs/performance.md read from a process of the session: context switches and
//! CPU per thread, CPU ticks, PSS without the GL driver, and the idle window that counts them.
//! `headless measure` is these on a command of the caller's.

use std::fmt::Display;
use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::process::Signal;
use serde_json::{Value, json};

use crate::error::Error;
use crate::procs::{nap, signal};
use crate::session::Session;

/// Sleeps, and ends a run when the caller's cancel flag is set (a signal at the command).
#[derive(Clone, Debug, Default)]
pub(crate) struct Pace {
    cancel: Option<Arc<AtomicBool>>,
}

impl Pace {
    pub(crate) fn new(cancel: Option<Arc<AtomicBool>>) -> Self {
        Self { cancel }
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    /// Waits `duration`, in steps so that a cancel is seen within a tenth of a second.
    pub(crate) fn sleep(&self, duration: Duration) -> Result<(), Error> {
        let step = Duration::from_millis(100);
        let mut left = duration;
        while !left.is_zero() {
            if self.cancelled() {
                return Err(Error::Interrupted);
            }
            let now = left.min(step);
            nap(now);
            left -= now;
        }
        if self.cancelled() {
            return Err(Error::Interrupted);
        }
        Ok(())
    }

    pub(crate) fn secs(&self, seconds: f64) -> Result<(), Error> {
        self.sleep(Duration::from_secs_f64(seconds))
    }
}

/// A line of output; a closed pipe is the caller's end, said as an error.
pub(crate) fn say(out: &mut dyn Write, text: impl Display) -> Result<(), Error> {
    writeln!(out, "{text}").map_err(|error| Error::io("output", error))
}

/// One thread's counters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Thread {
    pub(crate) tid: u32,
    pub(crate) name: String,
    pub(crate) switches: u64,
    pub(crate) run_ns: u64,
}

/// Per thread of `pid`: its name, context switches and nanoseconds on the CPU. A thread that ends
/// while it is read is left out.
pub(crate) fn thread_counters(proc: &Path, pid: u32) -> Vec<Thread> {
    let Ok(tasks) = fs::read_dir(proc.join(pid.to_string()).join("task")) else {
        return Vec::new();
    };
    let mut threads: Vec<Thread> = tasks
        .flatten()
        .filter_map(|task| {
            let tid = task.file_name().to_str()?.parse().ok()?;
            let status = fs::read_to_string(task.path().join("status")).ok()?;
            let schedstat = fs::read_to_string(task.path().join("schedstat")).ok()?;
            Some(Thread {
                tid,
                name: status
                    .lines()
                    .find_map(|line| line.strip_prefix("Name:"))
                    .map(|name| name.trim().to_owned())
                    .unwrap_or_default(),
                switches: status
                    .lines()
                    .filter(|line| line.contains("ctxt"))
                    .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
                    .sum(),
                run_ns: schedstat
                    .split_whitespace()
                    .next()
                    .and_then(|ns| ns.parse().ok())
                    .unwrap_or(0),
            })
        })
        .collect();
    threads.sort_by_key(|thread| thread.tid);
    threads
}

/// The CPU ticks (user and system) of `/proc/PID/stat`: fields 14 and 15, counted after the
/// command's closing parenthesis, which may hold spaces.
pub(crate) fn cpu_ticks_of(stat: &str) -> Option<u64> {
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    let mut fields = rest.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    Some(user + system)
}

fn cpu_ticks(proc: &Path, pid: u32) -> u64 {
    fs::read_to_string(proc.join(pid.to_string()).join("stat"))
        .ok()
        .and_then(|stat| cpu_ticks_of(&stat))
        .unwrap_or(0)
}

/// What an idle window of `idle` seconds, started at `second` of the minute in a shell `age`
/// seconds old (none when unknown), waits first: for the minute's tick when the window is short
/// enough to fit between two, and out of the shell's dim. 0 when it may start now.
pub(crate) fn idle_wait(idle: u64, second: u64, age: Option<u64>) -> u64 {
    if idle < 55 && second + idle >= 54 {
        61 - second
    } else if let Some(age) = age.filter(|age| age + idle >= 118 && *age < 126) {
        126 - age
    } else {
        0
    }
}

fn epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub(crate) fn epoch_secs() -> u64 {
    epoch().as_secs()
}

pub(crate) fn epoch_us() -> i64 {
    i64::try_from(epoch().as_micros()).unwrap_or(0)
}

/// What a thread did over a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThreadUse {
    pub(crate) tid: u32,
    pub(crate) name: String,
    pub(crate) switches: u64,
    pub(crate) cpu_us: u64,
}

/// What a process did over a window of `seconds`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IdleWindow {
    pub(crate) seconds: u64,
    pub(crate) cpu_ticks: u64,
    pub(crate) wakeups: u64,
    pub(crate) cpu_us: u64,
    /// The threads that switched or ran.
    pub(crate) threads: Vec<ThreadUse>,
}

impl IdleWindow {
    /// The window from the counters before and after it, counted per thread so that a thread
    /// ending in between doesn't skew it.
    pub(crate) fn between(seconds: u64, ticks: u64, before: &[Thread], after: &[Thread]) -> Self {
        let used: Vec<ThreadUse> = after
            .iter()
            .map(|now| {
                let was = before.iter().find(|thread| thread.tid == now.tid);
                ThreadUse {
                    tid: now.tid,
                    name: now.name.clone(),
                    switches: now
                        .switches
                        .saturating_sub(was.map_or(0, |was| was.switches)),
                    cpu_us: now.run_ns.saturating_sub(was.map_or(0, |was| was.run_ns)) / 1000,
                }
            })
            .collect();
        Self {
            seconds,
            cpu_ticks: ticks,
            wakeups: used.iter().map(|thread| thread.switches).sum(),
            cpu_us: used.iter().map(|thread| thread.cpu_us).sum(),
            threads: used
                .into_iter()
                .filter(|thread| thread.switches > 0 || thread.cpu_us > 0)
                .collect(),
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        json!({
            "seconds": self.seconds,
            "cpu_ticks": self.cpu_ticks,
            "wakeups": self.wakeups,
            "cpu_us": self.cpu_us,
            "threads": self.threads.iter().map(|thread| json!({
                "tid": thread.tid,
                "name": thread.name,
                "switches": thread.switches,
                "cpu_us": thread.cpu_us,
            })).collect::<Vec<_>>(),
        })
    }
}

/// What `pid` did over `idle` seconds. A window shorter than a minute is placed between two
/// minutes' starts, where a clock in the shell ticks, with a margin of five seconds for the reads
/// before and after it (a loaded machine takes a second for them). The example shell dims at 120 s
/// without input (`Idle.idle-for` in tests/e2e-shell/watchers.slint) and the compositor's idle
/// timer starts with the shell, so a window of a shell younger than that stays out of 118 to 126 s
/// of its age: the dim is a state change of the Idle and Gamma services, a few wakeups and frames
/// the shell is right to make.
pub(crate) fn idle_window(
    proc: &Path,
    pid: u32,
    idle: u64,
    shell_started: Option<u64>,
    pace: &Pace,
) -> Result<IdleWindow, Error> {
    // each wait moves the window, so the rules are asked again until neither asks for one
    loop {
        let now = epoch_secs();
        let age = shell_started.map(|started| now.saturating_sub(started));
        let wait = idle_wait(idle, now % 60, age);
        if wait == 0 {
            break;
        }
        pace.sleep(Duration::from_secs(wait))?;
    }
    let before = thread_counters(proc, pid);
    let ticks = cpu_ticks(proc, pid);
    pace.sleep(Duration::from_secs(idle))?;
    let after = thread_counters(proc, pid);
    let ticks = cpu_ticks(proc, pid).saturating_sub(ticks);
    Ok(IdleWindow::between(idle, ticks, &before, &after))
}

/// Waits until no thread of the process has run for a second, at most 30 s: the other windows,
/// the start-up animations and the frames that follow derived demand take longer on a loaded
/// machine than a fixed pause, and the idle window would count them. A timer that fires more often
/// than once a second never settles, and the idle window still counts it.
pub(crate) fn settle(proc: &Path, pid: u32, pace: &Pace) -> Result<(), Error> {
    pace.sleep(Duration::from_secs(1))?;
    let mut before = thread_counters(proc, pid);
    for _ in 0..30 {
        pace.sleep(Duration::from_secs(1))?;
        let after = thread_counters(proc, pid);
        if after == before {
            return Ok(());
        }
        before = after;
    }
    Ok(())
}

/// kB of PSS the GL driver's mappings hold, from the text of a `smaps`: llvmpipe's libLLVM and
/// libgallium are shared files that PSS splits among every process mapping them, so the total
/// measures the machine; the gates count the rest. The driver is libLLVM, libgallium,
/// `libGLX_mesa`, `libEGL_mesa`, `*_dri.so` and `libvulkan_*`.
pub(crate) fn driver_pss_kb(smaps: &str) -> u64 {
    const DRIVER: [&str; 6] = [
        "libLLVM",
        "libgallium",
        "libGLX_mesa",
        "libEGL_mesa",
        "_dri.so",
        "libvulkan_",
    ];
    let mut driver = false;
    let mut sum = 0;
    for line in smaps.lines() {
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or("");
        if first.contains('-') && !first.ends_with(':') {
            // an address range: perms, offset, device, inode, then the file
            driver = words
                .nth(4)
                .is_some_and(|file| DRIVER.iter().any(|name| file.contains(name)));
        } else if driver && first == "Pss:" {
            sum += words
                .next()
                .and_then(|kb| kb.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    sum
}

pub(crate) fn driver_pss(proc: &Path, pid: u32) -> u64 {
    fs::read_to_string(proc.join(pid.to_string()).join("smaps"))
        .map_or(0, |smaps| driver_pss_kb(&smaps))
}

/// A process the run started: ended by PID when the run ends, however it does.
#[derive(Debug)]
pub(crate) struct Process {
    child: Option<Child>,
    pub(crate) pid: u32,
    pub(crate) log: PathBuf,
}

impl Process {
    /// Runs `command` in a process group of its own with its output in `log`.
    pub(crate) fn start(mut command: Command, log: &Path) -> Result<Self, Error> {
        let out =
            fs::File::create(log).map_err(|error| Error::io(log.display().to_string(), error))?;
        let err = out
            .try_clone()
            .map_err(|error| Error::io(log.display().to_string(), error))?;
        command
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0);
        let child = command
            .spawn()
            .map_err(|error| Error::io(command.get_program().display().to_string(), error))?;
        Ok(Self {
            pid: child.id(),
            child: Some(child),
            log: log.to_path_buf(),
        })
    }

    pub(crate) fn exited(&mut self) -> bool {
        self.child
            .as_mut()
            .is_none_or(|child| child.try_wait().ok().flatten().is_some())
    }

    pub(crate) fn log_text(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Waits until the log has a line that holds `pattern`: the process ending first, or 30 s,
    /// are errors that name the log.
    pub(crate) fn wait_for_line(&mut self, pattern: &str, pace: &Pace) -> Result<(), Error> {
        for _ in 0..300 {
            if self.log_text().contains(pattern) {
                return Ok(());
            }
            if self.exited() {
                return Err(Error::Exited {
                    what: format!("the shell before \"{pattern}\""),
                    log: self.log.clone(),
                    output: tail(&self.log_text(), 20),
                });
            }
            pace.secs(0.1)?;
        }
        Err(Error::TimedOut {
            message: format!("no '{pattern}' within 30 s"),
            log: self.log.clone(),
        })
    }

    /// Ends the process: SIGTERM, and waits for it.
    pub(crate) fn stop(mut self) {
        self.end();
    }

    fn end(&mut self) {
        if let Some(mut child) = self.child.take() {
            if child.try_wait().ok().flatten().is_none() {
                signal(self.pid, Signal::TERM);
            }
            drop(child.wait());
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end();
    }
}

/// The last `lines` lines of `text`.
pub(crate) fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines);
    let mut kept = all.get(from..).unwrap_or_default().join("\n");
    kept.push('\n');
    kept
}

/// The text between the last `from` of a line and the number after its last `elapsed_ms=`.
fn elapsed_ms(line: &str) -> Option<(&str, u64)> {
    let at = line.rfind("elapsed_ms=")?;
    let digits: String = line
        .get(at + "elapsed_ms=".len()..)?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((line.get(..at)?, digits.parse().ok()?))
}

/// The milliseconds of every `first frame` line of the shell's log, with what stands between the
/// words and the number (the window's name).
pub(crate) fn first_frames(log: &str) -> Vec<(u64, String)> {
    log.lines()
        .filter_map(|line| {
            let (head, ms) = elapsed_ms(line)?;
            let after = head.get(head.rfind("first frame ")? + "first frame ".len()..)?;
            Some((ms, after.to_owned()))
        })
        .collect()
}

/// The milliseconds of the first `config compiled` line.
pub(crate) fn config_compile_ms(log: &str) -> Option<u64> {
    log.lines()
        .filter(|line| line.contains("config compiled"))
        .find_map(|line| elapsed_ms(line).map(|(_, ms)| ms))
}

/// The milliseconds of the first frame of the window `Bar`.
pub(crate) fn bar_first_frame_ms(log: &str) -> Option<u64> {
    log.lines()
        .filter(|line| line.contains("first frame window=\"Bar\""))
        .find_map(|line| elapsed_ms(line).map(|(_, ms)| ms))
}

/// The `Pss`, `Pss_Anon` and `Pss_File` lines of a `smaps_rollup`, in whole megabytes.
fn pss_lines(rollup: &str) -> Vec<String> {
    rollup
        .lines()
        .filter(|line| {
            ["Pss:", "Pss_Anon:", "Pss_File:"]
                .iter()
                .any(|key| line.starts_with(key))
        })
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let key = words.next()?;
            let kb: u64 = words.next()?.parse().ok()?;
            Some(format!("{key} {} MB", kb / 1024))
        })
        .collect()
}

/// The names of the threads, sorted and counted: `name×count, ...`.
fn thread_summary(threads: &[Thread]) -> String {
    let mut names: Vec<&str> = threads.iter().map(|thread| thread.name.as_str()).collect();
    names.sort_unstable();
    let mut groups: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match groups.last_mut() {
            Some((last, count)) if *last == name => *count += 1,
            _ => groups.push((name, 1)),
        }
    }
    groups
        .iter()
        .map(|(name, count)| format!("{name}×{count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `headless measure [--idle S] CMD...`: runs CMD in the session and reports its first frame,
/// idle wakeups and CPU over `idle` seconds, memory and threads.
pub fn measure(
    session: &Session,
    idle: u64,
    command: &[std::ffi::OsString],
    cancel: Option<Arc<AtomicBool>>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), Error> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| Error::invalid("usage: headless measure [--idle S] CMD..."))?;
    let pace = Pace::new(cancel);
    let mut shell_command = session.command(program)?;
    shell_command.args(args);
    // the fakes change state on their own clocks (the battery once a minute, a track that ends),
    // and the shell draws a frame for each: about 100 context switches under llvmpipe, none of
    // them idle
    if !session
        .procs
        .named(session.dir(), "headless-fakes")
        .is_empty()
    {
        say(
            err,
            "note: the fakes run in this session, so a few wakeups in the idle window are their changes, not idle",
        )?;
    }
    let proc = Path::new("/proc");
    let log = session.dir().join("log/measure.log");
    let mut shell = Process::start(shell_command, &log)?;
    let first_frame = |text: &str| text.contains("first frame");
    for _ in 0..300 {
        if first_frame(&shell.log_text()) {
            break;
        }
        if shell.exited() {
            write_log(err, &shell.log_text())?;
            return Err(Error::invalid("it exited before its first frame"));
        }
        pace.secs(0.1)?;
    }
    if !first_frame(&shell.log_text()) {
        say(err, tail(&shell.log_text(), 40).trim_end())?;
        return Err(Error::invalid(format!(
            "no first frame within 30 s, see {}",
            log.display()
        )));
    }
    let pid = shell.pid;
    settle(proc, pid, &pace)?;
    let window = idle_window(proc, pid, idle, None, &pace)?;
    let text = shell.log_text();
    say(out, "first frames (ms after process start):")?;
    for (ms, what) in first_frames(&text) {
        say(out, format!("  {ms}  {what}"))?;
    }
    if let Some(ms) = config_compile_ms(&text) {
        say(out, format!("config compile: {ms} ms"))?;
    }
    say(
        out,
        format!(
            "idle {idle} s: {} wakeups, {} CPU ticks",
            window.wakeups, window.cpu_ticks
        ),
    )?;
    for thread in &window.threads {
        say(
            out,
            format!(
                "  {}: {} switches, {} us",
                thread.name, thread.switches, thread.cpu_us
            ),
        )?;
    }
    let rollup =
        fs::read_to_string(proc.join(pid.to_string()).join("smaps_rollup")).unwrap_or_default();
    for line in pss_lines(&rollup) {
        say(out, line)?;
    }
    say(
        out,
        format!("threads: {}", thread_summary(&thread_counters(proc, pid))),
    )?;
    // stop kills the compositor too: a shell still shutting down would log the loss of it as an error
    shell.stop();
    say(out, format!("log: {}", log.display()))
}

fn write_log(err: &mut dyn Write, text: &str) -> Result<(), Error> {
    err.write_all(text.as_bytes())
        .map_err(|error| Error::io("output", error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_waits_for_the_minutes_tick_and_out_of_the_dim() {
        // idle second age: no shell, so only the minute's tick counts
        assert_eq!(idle_wait(50, 3, None), 0);
        assert_eq!(idle_wait(50, 4, None), 57);
        // a window of 55 s or more does not fit between two ticks
        assert_eq!(idle_wait(60, 40, None), 0);
        // a shell of 14 s at second 4 waits 57 s for the tick; the shell is then 71 s old at
        // second 1, and the 50 s window would hold the 120 s dim, so the next look waits it out
        assert_eq!(idle_wait(50, 4, Some(14)), 57);
        assert_eq!(idle_wait(50, 1, Some(71)), 55);
        assert_eq!(idle_wait(50, 1, Some(126)), 0);
        // the dim rule alone: the window would reach 118 s of the shell's age
        assert_eq!(idle_wait(30, 10, Some(90)), 36);
        assert_eq!(idle_wait(30, 10, Some(126)), 0);
        assert_eq!(idle_wait(30, 10, Some(20)), 0);
        // the edges
        assert_eq!(idle_wait(30, 23, None), 0);
        assert_eq!(idle_wait(30, 24, None), 37);
        assert_eq!(idle_wait(30, 10, Some(88)), 38);
        assert_eq!(idle_wait(30, 10, Some(87)), 0);
        assert_eq!(idle_wait(30, 10, Some(125)), 1);
    }

    #[test]
    fn the_ticks_are_the_user_and_system_time_after_the_commands_parenthesis() {
        let stat = "123 (a (weird) name) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17";
        // after the `)`: S is field 3, so utime (14) is the 12th word and stime (15) the 13th
        assert_eq!(cpu_ticks_of(stat), Some(11 + 12));
        assert_eq!(cpu_ticks_of("1 (x) S"), None);
        assert_eq!(cpu_ticks_of("no parenthesis"), None);
    }

    fn thread(tid: u32, name: &str, switches: u64, run_ns: u64) -> Thread {
        Thread {
            tid,
            name: name.to_owned(),
            switches,
            run_ns,
        }
    }

    #[test]
    fn a_window_counts_each_thread_against_its_own_start() {
        let before = [thread(1, "main", 10, 5_000), thread(2, "gone", 3, 1_000)];
        let after = [
            thread(1, "main", 14, 9_999),
            // a thread that started inside the window counts whole
            thread(3, "new", 2, 2_500),
            thread(4, "quiet", 0, 0),
        ];
        let window = IdleWindow::between(50, 3, &before, &after);
        assert_eq!(window.wakeups, 6);
        // 4_999 ns and 2_500 ns, each floored to microseconds before they are summed
        assert_eq!(window.cpu_us, 4 + 2);
        assert_eq!(window.cpu_ticks, 3);
        assert_eq!(
            window
                .threads
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            ["main", "new"]
        );
        let value = window.to_value();
        assert_eq!(value["seconds"], 50);
        assert_eq!(value["threads"][1]["cpu_us"], 2);
        let empty = IdleWindow::between(10, 0, &[], &[]);
        assert_eq!(
            (empty.wakeups, empty.cpu_us, empty.threads.len()),
            (0, 0, 0)
        );
    }

    #[test]
    fn the_drivers_share_is_the_pss_of_its_mappings() {
        let smaps = "\
7f00-7f10 r-xp 00000000 08:01 11 /nix/store/a/lib/libLLVM.so.19
Size:               64 kB
Pss:               100 kB
Pss_Anon:            0 kB
7f20-7f30 r--p 00000000 08:01 12 /nix/store/b/lib/dri/swrast_dri.so
Pss:                20 kB
7f40-7f50 rw-p 00000000 00:00 0 [heap]
Pss:               999 kB
7f60-7f70 r-xp 00000000 08:01 13 /nix/store/c/lib/libc.so.6
Pss:               500 kB
VmFlags: rd ex mr mw me sd
7f80-7f90 r-xp 00000000 08:01 14
Pss:                 7 kB
";
        assert_eq!(driver_pss_kb(smaps), 120);
        assert_eq!(driver_pss_kb(""), 0);
    }

    #[test]
    fn the_log_gives_the_first_frames_and_the_compile() {
        let log = "\
INFO config compiled elapsed_ms=82
INFO first frame window=\"Bar\" elapsed_ms=319
INFO first frame window=\"Dock\" elapsed_ms=401 extra=1
noise elapsed_ms=5
INFO config compiled elapsed_ms=90
";
        assert_eq!(config_compile_ms(log), Some(82));
        assert_eq!(bar_first_frame_ms(log), Some(319));
        // what stands between the words and the last number of a line
        assert_eq!(
            first_frames(log),
            vec![
                (319, "window=\"Bar\" ".to_owned()),
                (401, "window=\"Dock\" ".to_owned())
            ]
        );
        assert_eq!(config_compile_ms("nothing"), None);
        assert_eq!(
            bar_first_frame_ms("first frame window=\"Dock\" elapsed_ms=1"),
            None
        );
    }

    #[test]
    fn memory_and_threads_are_summarised_for_a_person() {
        assert_eq!(
            pss_lines("Rss: 5 kB\nPss: 2048 kB\nPss_Anon: 1023 kB\nPss_File: 3072 kB\n"),
            ["Pss: 2 MB", "Pss_Anon: 0 MB", "Pss_File: 3 MB"]
        );
        let threads = [
            thread(1, "b", 0, 0),
            thread(2, "a", 0, 0),
            thread(3, "b", 0, 0),
        ];
        assert_eq!(thread_summary(&threads), "a×1, b×2");
        assert_eq!(thread_summary(&[]), "");
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc\n");
    }

    #[test]
    fn a_cancelled_pace_ends_a_sleep() {
        let flag = Arc::new(AtomicBool::new(false));
        let pace = Pace::new(Some(Arc::clone(&flag)));
        assert!(pace.sleep(Duration::from_millis(10)).is_ok());
        flag.store(true, Ordering::Relaxed);
        assert!(matches!(
            pace.sleep(Duration::from_secs(30)),
            Err(Error::Interrupted)
        ));
    }

    #[test]
    fn the_counters_of_a_process_are_read_from_its_threads() {
        let me = std::process::id();
        let threads = thread_counters(Path::new("/proc"), me);
        assert!(threads.iter().any(|thread| thread.tid == me));
        assert_eq!(thread_counters(Path::new("/proc"), u32::MAX).len(), 0);
        assert!(cpu_ticks(Path::new("/proc"), me) < u64::MAX);
    }
}
