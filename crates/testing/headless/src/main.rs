//! `headless`: a private sway, Hyprland or niri session for screenshots, input and measurements,
//! invisible to the live desktop. The rules it follows are in docs/testing.md, "Headless session";
//! the library does the work, this is its command line.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the command's output is its interface"
)]

use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use atria_headless::{
    BenchOptions, Compositor, Error, Gpu, Held, Session, StartOptions, Walk, pruned_note,
    valid_name,
};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = include_str!("usage.txt");

/// A failed command: its message, which is printed after `headless: `.
#[derive(Debug)]
struct Failure(String);

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        // what a process that ended said, before the error names its log
        match &error {
            Error::Exited { output, .. } | Error::Sandbox { output, .. } if !output.is_empty() => {
                eprint!("{output}");
            }
            _ => {}
        }
        Self(error.to_string())
    }
}

fn fail(message: impl Into<String>) -> Failure {
    Failure(message.into())
}

type Outcome = Result<ExitCode, Failure>;

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1).collect()) {
        Ok(code) => code,
        Err(Failure(message)) => {
            eprintln!("headless: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: Vec<OsString>) -> Outcome {
    let mut name = "default".to_owned();
    loop {
        match args.first().and_then(|word| word.to_str()) {
            Some("-n" | "--name") => {
                name = args
                    .get(1)
                    .map(|word| word.to_string_lossy().into_owned())
                    .unwrap_or_default();
                args.drain(..args.len().min(2));
            }
            Some("-h" | "--help") => {
                print!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            _ => break,
        }
    }
    if args.is_empty() {
        eprint!("{USAGE}");
        return Ok(ExitCode::FAILURE);
    }
    // the name becomes a path that start deletes
    if !valid_name(&name) {
        return Err(fail("a session name is letters, digits, - and _"));
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .ok_or_else(|| fail("XDG_RUNTIME_DIR is not set"))?;
    let root = PathBuf::from(runtime).join("atria-headless");
    let session = Session::new(&root, &name)?;
    let command = args.remove(0);
    let command = command.to_string_lossy();
    match &*command {
        "start" => start(&session, &args),
        "stop" => {
            session.stop()?;
            println!(
                "stopped {name}, logs and e2e artefacts stay in {} until the next start, or until another start prunes it",
                session.dir().display()
            );
            Ok(ExitCode::SUCCESS)
        }
        "status" => {
            println!("{}", session.status()?);
            Ok(ExitCode::SUCCESS)
        }
        "list" => {
            for entry in session.list() {
                println!("{}\t{}\t{} MiB", entry.name, entry.state.word(), entry.mib);
            }
            Ok(ExitCode::SUCCESS)
        }
        "run" => {
            let (program, rest) = args.split_first().ok_or_else(|| fail("run: no command"))?;
            Ok(exec(session.command(program)?.args(rest), program))
        }
        "spawn" => {
            let started = session.spawn(&args)?;
            println!("pid {}, log {}", started.pid, started.log.display());
            Ok(ExitCode::SUCCESS)
        }
        "shot" => shot(&session, &args),
        "input" => {
            let mut command = session.input_command(&args)?;
            Ok(exec(&mut command, &OsString::from("headless-input")))
        }
        "fakes" => fakes(&session, &args),
        "lock-shell" => lock_shell(&session, &args),
        "grab" => grab(&session, &args),
        "keyboard" => keyboard(&session, &args),
        "watch" => watch(&session, &args),
        "measure" => measure(&session, &args),
        "bench" => bench(&session, &args),
        _ => {
            eprint!("{USAGE}");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Replaces this process with `command`; what comes back is why it could not, with the status a
/// shell gives: 127 for a program that is not there, 126 for one that cannot run.
fn exec(command: &mut std::process::Command, program: &OsString) -> ExitCode {
    let error = command.exec();
    eprintln!("headless: {}: {error}", program.to_string_lossy());
    ExitCode::from(if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

/// SIGINT and SIGTERM set the flag a start polls. Their handlers run on a thread of its own and no
/// signal is blocked, so the processes the start spawns keep the default dispositions. A second
/// signal while the start cleans up is taken and ignored.
fn cancel_on_signals() -> Option<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    let on_signal = Arc::clone(&flag);
    let (installed, answer) = mpsc::channel();
    thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            let _sent = installed.send(false);
            return;
        };
        runtime.block_on(async {
            let (Ok(mut interrupt), Ok(mut terminate)) = (
                signal(SignalKind::interrupt()),
                signal(SignalKind::terminate()),
            ) else {
                let _sent = installed.send(false);
                return;
            };
            let _sent = installed.send(true);
            loop {
                tokio::select! {
                    _ = interrupt.recv() => {}
                    _ = terminate.recv() => {}
                }
                on_signal.store(true, Ordering::Relaxed);
            }
        });
    });
    answer
        .recv()
        .is_ok_and(|installed| installed)
        .then_some(flag)
}

/// The options of `start`.
fn parse_start(args: &[OsString]) -> Result<StartOptions, Failure> {
    let mut options = StartOptions::default();
    let mut words = args
        .iter()
        .map(|word| word.to_string_lossy().into_owned())
        .peekable();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--scale" => {
                let value = words
                    .next()
                    .ok_or_else(|| fail("start: --scale needs a factor"))?;
                options.scale = value.parse().map_err(|_error| {
                    fail(format!("start: --scale needs a number, not {value}"))
                })?;
            }
            "--outputs" => {
                let value = words
                    .next()
                    .ok_or_else(|| fail("start: --outputs needs a count"))?;
                options.outputs = value.parse().map_err(|_error| {
                    fail(format!("start: --outputs needs a count, not {value}"))
                })?;
            }
            "--gpu" => {
                options.gpu = Some(match words.next_if(|next| next.starts_with("/dev/dri/")) {
                    Some(node) => Gpu::Node(PathBuf::from(node)),
                    None => Gpu::First,
                });
            }
            "--hyprland" => options.compositor = Compositor::Hyprland,
            "--niri" => options.compositor = Compositor::Niri,
            other => return Err(fail(format!("start: unknown option {other}"))),
        }
    }
    Ok(options)
}

fn start(session: &Session, args: &[OsString]) -> Outcome {
    let mut options = parse_start(args)?;
    options.cancel = cancel_on_signals();
    let pruned = session.start(&options)?;
    if !pruned.is_empty() {
        eprintln!("{}", pruned_note(&pruned));
    }
    println!("{}", session.status()?);
    Ok(ExitCode::SUCCESS)
}

/// What `shot` takes: the file, a region, and how long to wait first.
#[derive(Debug, PartialEq)]
struct ShotArgs {
    out: PathBuf,
    region: Option<String>,
    wait: Duration,
}

fn parse_shot(args: &[OsString]) -> Result<ShotArgs, Failure> {
    let (mut out, mut region, mut wait) = (None::<PathBuf>, None::<String>, Duration::ZERO);
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--wait" {
            let seconds = words
                .next()
                .ok_or_else(|| fail("--wait needs seconds"))?
                .to_string_lossy()
                .into_owned();
            wait = seconds
                .parse::<f64>()
                .ok()
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .ok_or_else(|| fail(format!("shot: --wait needs seconds, not {seconds}")))?;
        } else if out.is_none() {
            out = Some(PathBuf::from(word));
        } else if region.is_none() {
            region = Some(word.to_string_lossy().into_owned());
        } else {
            return Err(fail("shot: too many arguments"));
        }
    }
    let out = out.ok_or_else(|| fail("usage: headless shot FILE [\"X,Y WxH\"] [--wait S]"))?;
    Ok(ShotArgs { out, region, wait })
}

fn shot(session: &Session, args: &[OsString]) -> Outcome {
    let ShotArgs { out, region, wait } = parse_shot(args)?;
    session.shot(&out, region.as_deref(), wait)?;
    println!("{}", out.display());
    Ok(ExitCode::SUCCESS)
}

fn fakes(session: &Session, args: &[OsString]) -> Outcome {
    if args.first().is_some_and(|word| word == "--stop") {
        session.stop_fakes();
        println!("fakes stopped");
        return Ok(ExitCode::SUCCESS);
    }
    if args.len() > 1 {
        return Err(fail("usage: headless fakes [--stop | SCENARIO]"));
    }
    let started = session.fakes(args.first().map(Path::new), None)?;
    if let Some(ready) = &started.ready {
        println!("{ready}");
    }
    println!("pid {}, log {}", started.pid, started.log.display());
    Ok(ExitCode::SUCCESS)
}

fn walked(started: &atria_headless::Background) -> ExitCode {
    println!("pid {}, log {}", started.pid, started.log.display());
    ExitCode::SUCCESS
}

fn stopped(session: &Session, tool: Walk) -> ExitCode {
    let program = tool.program();
    if session.stop_named(program) == 0 {
        eprintln!("headless: no {program} runs in this session");
    } else {
        println!("{program} stopped");
    }
    ExitCode::SUCCESS
}

fn lock_shell(session: &Session, args: &[OsString]) -> Outcome {
    let [config] = args else {
        return Err(fail(
            "usage: headless lock-shell CONFIG | headless lock-shell --stop",
        ));
    };
    if config == "--stop" {
        return Ok(stopped(session, Walk::LockShell));
    }
    let real = std::fs::canonicalize(config)
        .ok()
        .filter(|path| path.is_dir())
        .ok_or_else(|| {
            fail(format!(
                "lock-shell: no config directory {}",
                config.to_string_lossy()
            ))
        })?;
    Ok(walked(
        &session.walk(Walk::LockShell, &[real.into_os_string()])?,
    ))
}

fn grab(session: &Session, args: &[OsString]) -> Outcome {
    let usage = || fail("usage: headless grab [--greedy | --stop]");
    match args {
        [] => Ok(walked(&session.walk(Walk::Grab, &[])?)),
        [word] if word == "--greedy" => Ok(walked(&session.walk(Walk::Grab, args)?)),
        [word] if word == "--stop" => Ok(stopped(session, Walk::Grab)),
        _ => Err(usage()),
    }
}

fn keyboard(session: &Session, args: &[OsString]) -> Outcome {
    match args.first().and_then(|word| word.to_str()) {
        Some("--hold") => {
            match session.keyboard_hold()? {
                Held::Started => println!("keyboard held"),
                Held::AlreadyHeld => println!("keyboard already held"),
            }
            Ok(ExitCode::SUCCESS)
        }
        Some("--release") => {
            session.keyboard_release();
            println!("keyboard released");
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(fail("usage: headless keyboard --hold | --release")),
    }
}

/// `watch`: the VNC view of a running session, which a person opens with their own viewer.
fn watch(session: &Session, args: &[OsString]) -> Outcome {
    if !args.is_empty() {
        return Err(fail("usage: headless watch"));
    }
    let socket = session.watch()?;
    println!("{}", socket.display());
    println!("vncviewer {}", socket.display());
    Ok(ExitCode::SUCCESS)
}

/// `measure [--idle S] CMD...`: the numbers of docs/performance.md for a command run in the session.
fn measure(session: &Session, args: &[OsString]) -> Outcome {
    let (idle, command) = match args {
        [flag, seconds, command @ ..] if flag == "--idle" => {
            let seconds = seconds.to_string_lossy();
            let idle = seconds
                .parse()
                .map_err(|_error| fail(format!("measure: --idle needs seconds, not {seconds}")))?;
            (idle, command)
        }
        [flag] if flag == "--idle" => return Err(fail("--idle needs seconds")),
        command => (30, command),
    };
    if command.is_empty() {
        return Err(fail("usage: headless measure [--idle S] CMD..."));
    }
    atria_headless::measure(
        session,
        idle,
        command,
        cancel_on_signals(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )?;
    Ok(ExitCode::SUCCESS)
}

/// `bench [OPTIONS]`: exits 1 when a gate of the budgets fails.
fn bench(session: &Session, args: &[OsString]) -> Outcome {
    let options = BenchOptions::parse(args)?;
    let passed = atria_headless::bench(
        session,
        &options,
        cancel_on_signals(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )?;
    Ok(if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn message(failure: Result<impl std::fmt::Debug, Failure>) -> String {
        failure.expect_err("a failure").0
    }

    #[test]
    fn start_takes_a_scale_outputs_a_gpu_and_a_compositor() {
        let options = parse_start(&words(&["--scale", "2", "--outputs", "3"])).expect("options");
        assert!((options.scale - 2.0).abs() < f64::EPSILON);
        assert_eq!(options.outputs, 3);
        assert_eq!(options.compositor, Compositor::Sway);
        assert_eq!(options.gpu, None);
        let options = parse_start(&words(&["--hyprland", "--gpu"])).expect("options");
        assert_eq!(options.compositor, Compositor::Hyprland);
        assert_eq!(options.gpu, Some(Gpu::First));
        let options = parse_start(&words(&["--gpu", "/dev/dri/renderD129", "--scale", "1.5"]))
            .expect("options");
        assert_eq!(
            options.gpu,
            Some(Gpu::Node(PathBuf::from("/dev/dri/renderD129")))
        );
        assert!((options.scale - 1.5).abs() < f64::EPSILON);
        // a word that is not a node belongs to the next option
        let options = parse_start(&words(&["--gpu", "--outputs", "2"])).expect("options");
        assert_eq!(options.gpu, Some(Gpu::First));
        assert_eq!(options.outputs, 2);
    }

    #[test]
    fn start_refuses_what_it_does_not_know_with_the_old_messages() {
        assert_eq!(
            message(parse_start(&words(&["--fast"]))),
            "start: unknown option --fast"
        );
        assert_eq!(
            message(parse_start(&words(&["--scale"]))),
            "start: --scale needs a factor"
        );
        assert_eq!(
            message(parse_start(&words(&["--outputs"]))),
            "start: --outputs needs a count"
        );
        assert!(
            message(parse_start(&words(&["--scale", "big"]))).contains("--scale needs a number")
        );
        assert!(
            message(parse_start(&words(&["--outputs", "-1"]))).contains("--outputs needs a count")
        );
    }

    #[test]
    fn shot_takes_a_file_a_region_and_a_wait_in_any_order() {
        let shot = parse_shot(&words(&["a.png"])).expect("shot");
        assert_eq!(
            shot,
            ShotArgs {
                out: PathBuf::from("a.png"),
                region: None,
                wait: Duration::ZERO
            }
        );
        let shot = parse_shot(&words(&["--wait", "0.5", "a.png", "10,20 30x40"])).expect("shot");
        assert_eq!(shot.region.as_deref(), Some("10,20 30x40"));
        assert_eq!(shot.wait, Duration::from_millis(500));
        assert_eq!(
            message(parse_shot(&words(&["a", "b", "c"]))),
            "shot: too many arguments"
        );
        assert!(message(parse_shot(&[])).starts_with("usage: headless shot FILE"));
        assert!(
            message(parse_shot(&words(&["a", "--wait", "soon"]))).contains("--wait needs seconds")
        );
    }

    #[test]
    fn the_usage_names_every_command() {
        for command in [
            "start",
            "stop",
            "list",
            "status",
            "run",
            "spawn",
            "shot",
            "input",
            "measure",
            "bench",
            "fakes",
            "lock-shell",
            "grab",
            "keyboard",
            "watch",
        ] {
            assert!(
                USAGE
                    .lines()
                    .any(|line| line.trim_start().starts_with(command)),
                "{command}"
            );
        }
        assert!(USAGE.starts_with("usage: headless [-n NAME] COMMAND [ARGS...]"));
    }
}
