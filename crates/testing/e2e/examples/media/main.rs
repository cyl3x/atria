//! `just update media EXAMPLE_DIR|FLOW_FILE OUT_DIR [--scale 1|2]` (or `cargo run -p atria-e2e
//! --example media -- …`): the media of an example's README from the flow file it owns
//! (`EXAMPLE/media.toml`), made in private headless sessions that show nothing of this machine
//! (`driver.rs`; both scales without `--scale`). A flow file instead of an example's directory is
//! the tour (tools/media/tour.toml): one terminal and a calm window, from which the recording
//! starts the examples it lists. Needs ffmpeg, foot, grim, notify-send, sway, swaybg, unshare and
//! wl-copy on the PATH, which `nix develop` has; `MEDIA_NO_BUILD=1` skips the cargo build of the
//! binaries the run starts.
//!
//! The same binary runs the captures inside a session (`--capture`, with the options the driver
//! hands it) and the half of the driver that runs in the namespaces (`--inner`).
//! Every capture is checked for placement first, and a capture that fails its check or its budget
//! is reported and leaves no file.
//!
//! - **Flow file:** top-level `icon-theme`, `sway` (commands run once), `between` (steps after
//!   each capture), `[terminal]` (the demo terminals' colours) and `[settings]` (keys over the
//!   example's `settings.toml`, for the run only), then `[[capture]]`: `name`, `kind` (`shot`,
//!   `gif`, `video`), `scale`, `crop` (`full`, `NAMESPACE`, `NAMESPACE#ID`, `NAMESPACE#label=TEXT`,
//!   `NAMESPACE#*`), `margin` and `steps` (listed in `flow.rs`). A gif takes `fps` (15 or 30),
//!   `budget` (bytes, 1.5 MB by default) and `mp4 = true`, and draws the pointer. `sway output *
//!   resolution WxH` resizes the output.
//! - **Pace:** `pace = 1.2` runs the recordings 1.2 times as fast as written: every wait, glide, dwell
//!   and typing pause divides by it, and stills and the shell's own animations keep their time.
//! - **Wallpaper:** the session draws the generated picture with swaybg; `background = "#rrggbb"` draws
//!   that colour instead, for a shell that paints its corners in it. The shell runs with
//!   `ATRIA_INPUT_METHOD` of the flow's `input-method` (`always`: its on-screen keyboard types into
//!   the session's windows), unset by default.
//! - **Video:** `kind = "video"` makes an MP4 alone, no budget.
//! - **GPU:** with `gpu = true` (the default) or `--gpu`, the session's sway renders on a render
//!   node and the gifs and videos run the shell with `ATRIA_RENDERER=gpu`; `--software` and
//!   `gpu = false` turn it off. The stills stay on the software renderer.
//! - **Pointer steps:** the pointer is a person's. `move PLACE [MS]` glides there (minimum-jerk
//!   ease on a slight curve, 250 to 650 ms by distance unless given, sampled every 8 ms);
//!   `click`, `rightclick` glide, rest 120 ms and press for 80 ms; `hover PLACE [MS]` rests (600
//!   by default); `scroll PLACE NOTCHES` turns the wheel a notch every 90 ms; `drag FROM TO`
//!   holds the button between two places. A `PLACE` is `NAMESPACE#ID`, `NAMESPACE#label=TEXT` or
//!   `X,Y` on the layout. `slowtype MS TEXT` types about `MS` apart with a jitter fixed by the
//!   text. The pointer is drawn in every frame as an anti-aliased arrow at the session's scale.
//! - **Tour:** a flow file as `EXAMPLE_DIR` (`tools/media/tour.toml`) runs a terminal that
//!   starts the listed `examples`, each staged at `~/atria/examples/NAME` with its own
//!   `[settings]`. A capture with `shell = "none"` reaches whichever shell answers the session's
//!   socket (steps `slowtype`, `wait-up`, `wait-gone`, `pointer-off`).
//! - **Key captions:** a `key` or `chord` step shows its keys (`Super + Space`) at the bottom centre
//!   of gifs and videos, from the press to 600 ms after; typed text and stills have none.
//! - **Placement:** before every shot and at both ends of a gif, windows must lie inside their
//!   output, edge windows touch their edge and no named element is clipped.
//! - **Isolation:** private user, pid, mount and UTS namespaces (host name `demo`; memory,
//!   uptime and load masked), a fresh `HOME`, curated applications, a generated wallpaper copied
//!   to `~/Pictures/wallpaper.png` there, `tools/media/scenario.toml` for the fakes, the user's
//!   fonts (`fonts.txt`).
//! - **Frames:** compressed to PNG as they arrive, in `OUT_DIR/.frames-NAME` (about 0.1 MB each
//!   at 1080p), removed after the run. The runner waits for the shell's first frame before a
//!   capture.

#![expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "a command line tool reports on its terminal"
)]

mod apps;
mod check;
mod driver;
mod flow;
mod motion;
mod record;

use std::cell::{Cell, RefCell};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use atria_e2e::{Bounds, Button, Locator, Pointer, Session, Shell, fakes};
use serde_json::json;

use flow::{Flow, Kind, Place, Plan, ShellKind, Step, Target, merge_settings};
use motion::{Glide, faster, typing_pauses};
use record::{Caption, Encoding, PointerAt, Recorder, caption_text};

/// How long no window may have drawn for a picture to count as at rest.
const REST: Duration = Duration::from_millis(300);
/// How long a window may keep drawing before `settle` gives up.
const SETTLE_WITHIN: Duration = Duration::from_secs(20);
/// How often a glide moves the pointer: faster than any capture's frame rate.
const GLIDE_TICK: Duration = Duration::from_millis(8);
/// The pointer's rest on a target before a press, and how long a click holds the button.
const DWELL: Duration = Duration::from_millis(120);
const PRESS: Duration = Duration::from_millis(80);
/// The time between the notches of a scroll.
const NOTCH: Duration = Duration::from_millis(90);

static PANIC: Mutex<String> = Mutex::new(String::new());

#[expect(
    clippy::disallowed_methods,
    reason = "a flow waits for the clock, which no event ends"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("media: {error}");
            ExitCode::FAILURE
        }
    }
}

/// What the command line asks for.
enum Mode {
    /// The run: the namespaces, the desktop, a session per scale.
    Drive(driver::Drive),
    /// The half of the run that is inside the namespaces.
    Inner(driver::Inner),
    /// The captures, in the session the driver started.
    Capture(Arguments),
}

struct Arguments {
    example: PathBuf,
    out: PathBuf,
    scale: u32,
    flow: PathBuf,
}

const USAGE: &str = "usage: media EXAMPLE_DIR|FLOW_FILE OUT_DIR [--scale 1|2] [--gpu|--software]";

fn scale_of(word: Option<String>) -> Result<u32, String> {
    word.and_then(|text| text.parse::<u32>().ok())
        .filter(|scale| (1..=2).contains(scale))
        .ok_or_else(|| USAGE.to_owned())
}

fn mode() -> Result<Mode, String> {
    let words: Vec<String> = env::args().skip(1).collect();
    let rest = words.get(1..).unwrap_or_default();
    match words.first().map(String::as_str) {
        Some("--inner") => return driver::Inner::parse(rest).map(Mode::Inner),
        Some("--capture") => return capture_arguments(rest).map(Mode::Capture),
        _ => {}
    }
    let mut paths = Vec::new();
    let mut scales = vec![1, 2];
    let mut gpu = None;
    let mut args = words.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--scale" {
            scales = vec![scale_of(args.next())?];
        } else if arg == "--gpu" {
            gpu = Some(true);
        } else if arg == "--software" {
            gpu = Some(false);
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    let [example, out] = <[PathBuf; 2]>::try_from(paths).map_err(|_error| USAGE)?;
    let example =
        fs::canonicalize(&example).map_err(|error| format!("{}: {error}", example.display()))?;
    let out = std::path::absolute(&out).map_err(|error| format!("{}: {error}", out.display()))?;
    // a flow file instead of an example's directory is the tour
    let (example, tour) = if example.is_file() {
        (driver::repo_root().join("examples"), Some(example))
    } else {
        (example, None)
    };
    if tour.is_none() && !example.join("media.toml").is_file() {
        return Err(format!("no {}/media.toml", example.display()));
    }
    Ok(Mode::Drive(driver::Drive {
        example,
        out,
        scales,
        tour,
        gpu,
    }))
}

/// The captures' options: `EXAMPLE OUT --scale 1|2 [--flow FILE]`.
fn capture_arguments(words: &[String]) -> Result<Arguments, String> {
    let mut paths = Vec::new();
    let mut scale = 1;
    let mut flow = None;
    let mut args = words.iter().cloned();
    while let Some(arg) = args.next() {
        if arg == "--scale" {
            scale = scale_of(args.next())?;
        } else if arg == "--flow" {
            flow = Some(PathBuf::from(args.next().ok_or(USAGE)?));
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    let [example, out] = <[PathBuf; 2]>::try_from(paths).map_err(|_error| USAGE)?;
    let example =
        fs::canonicalize(&example).map_err(|error| format!("{}: {error}", example.display()))?;
    let flow = flow.unwrap_or_else(|| example.join("media.toml"));
    Ok(Arguments {
        example,
        out,
        scale,
        flow,
    })
}

/// Everything a step needs from the run.
struct Run<'a> {
    shell: &'a Shell,
    session: &'a Session,
    scale: u32,
    out: &'a Path,
    pointer: Arc<PointerAt>,
    /// The notifications the steps sent, ended after the capture.
    notified: RefCell<Vec<Sent>>,
    /// The `notify-send` processes that wait for their banner's buttons.
    holding: RefCell<Vec<Held>>,
    /// The keys pressed since the recording began.
    captions: RefCell<Vec<Caption>>,
    /// The flow's pace, and the pace of the capture that runs: recordings take the flow's, stills
    /// wait as long as their animations need.
    flow_pace: f64,
    pace: Cell<f64>,
    /// What to run when a notification's button is pressed: its key and a command.
    on_action: Arc<Actions>,
    /// Whether a capture has replaced the session's demo windows.
    arranged: RefCell<Option<Vec<String>>>,
}

/// What a capture made.
struct Made {
    file: String,
    width: u32,
    height: u32,
    frames: usize,
    bytes: u64,
    /// Mean and longest gap between a gif's frames, in milliseconds.
    interval_ms: (f64, f64),
}

fn run() -> Result<bool, String> {
    match mode()? {
        Mode::Drive(drive) => {
            let file = drive
                .tour
                .clone()
                .unwrap_or_else(|| drive.example.join("media.toml"));
            let text = fs::read_to_string(&file)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            let flow = Flow::load(&text).map_err(|error| format!("{}: {error}", file.display()))?;
            driver::drive(&drive, &flow)
        }
        Mode::Inner(inner) => driver::inner(&inner),
        Mode::Capture(arguments) => capture(arguments),
    }
}

#[expect(clippy::too_many_lines, reason = "the run's sequence")]
fn capture(arguments: Arguments) -> Result<bool, String> {
    let Arguments {
        example,
        out,
        scale,
        flow: flow_path,
    } = arguments;
    let text = fs::read_to_string(&flow_path)
        .map_err(|error| format!("{}: {error}", flow_path.display()))?;
    let flow = Flow::load(&text).map_err(|error| format!("{}: {error}", flow_path.display()))?;
    let between = flow.between()?;
    let settings = flow.settings;
    let input_method = flow.input_method.clone();
    let flow_pace = flow.pace;
    let plans = flow
        .capture
        .into_iter()
        .map(Plan::new)
        .collect::<Result<Vec<_>, _>>()?;
    names_differ(&plans)?;
    fs::create_dir_all(&out).map_err(|error| format!("{}: {error}", out.display()))?;
    remove_stale_frames(&out);
    let session = Session::require();
    if (session.output_scale() - f64::from(scale)).abs() > 0.01 {
        return Err(format!(
            "the session's output is at scale {}, not {scale}: start it with `headless start --scale {scale}`",
            session.output_scale()
        ));
    }
    panic::set_hook(Box::new(|info| {
        *PANIC.lock().unwrap_or_else(PoisonError::into_inner) = info.to_string();
    }));
    let pointer = PointerAt::new();
    // the icon theme where the shell reads GTK's (the system's icons, whatever this desktop says)
    let theme = env::var("MEDIA_ICON_THEME")
        .ok()
        .or(flow.icon_theme.clone());
    let config_home = session.dir().join("media-config");
    if let Some(theme) = &theme {
        write_theme(&config_home, theme)?;
    }
    stage(&example, &flow.examples)?;
    let example = with_settings(example, settings, &session)?;
    let mut compositor_set = false;
    let mut results = Vec::new();
    // the recordings run on the GPU renderer, the stills on the software one
    let gpu_wanted = env::var_os("MEDIA_GPU").is_some_and(|value| value == "1");
    for (kind, gpu) in [
        (ShellKind::Atria, false),
        (ShellKind::Atria, true),
        (ShellKind::LockShell, false),
        (ShellKind::None, false),
    ] {
        let mine: Vec<&Plan> = plans
            .iter()
            .filter(|plan| {
                plan.capture.shell == kind
                    && plan.capture.scale.has(scale)
                    && (gpu_wanted && plan.capture.kind.records() && kind == ShellKind::Atria)
                        == gpu
            })
            .collect();
        if mine.is_empty() {
            continue;
        }
        let shell = launch(
            kind,
            &example,
            theme.as_deref().map(|_| config_home.as_path()),
            gpu,
            input_method.as_deref(),
        );
        let run = Run {
            shell: &shell,
            session: &session,
            scale,
            out: &out,
            pointer: Arc::clone(&pointer),
            notified: RefCell::new(Vec::new()),
            holding: RefCell::new(Vec::new()),
            captions: RefCell::new(Vec::new()),
            flow_pace,
            pace: Cell::new(1.0),
            on_action: Arc::new(Mutex::new(Vec::new())),
            arranged: RefCell::new(None),
        };
        if !compositor_set {
            for command in &flow.sway {
                guarded(|| session.try_swaymsg(&[command]))?;
            }
            compositor_set = true;
        }
        // a shell the terminal starts is not there to settle or to bring to rest
        let between = if kind == ShellKind::None {
            Vec::new()
        } else {
            guarded(|| run.settle())?;
            guarded(|| run.steps(&between))?;
            between.clone()
        };
        for plan in mine {
            results.push(run.one(plan, &between));
        }
    }
    let file = out.join(format!("captures-{scale}.json"));
    fs::write(
        &file,
        serde_json::to_string_pretty(&results).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("{}: {error}", file.display()))?;
    Ok(results.iter().all(|one| one["ok"] == true))
}

/// Starts the shell of `kind` on `config`, or attaches to whichever one the terminal starts.
/// `config_home` holds the GTK settings that name the icon theme, when there is one.
fn launch(
    kind: ShellKind,
    config: &Path,
    config_home: Option<&Path>,
    gpu: bool,
    input_method: Option<&str>,
) -> Shell {
    let (name, var, config_first) = match kind {
        ShellKind::Atria => ("atria", "MEDIA_ATRIA", false),
        ShellKind::LockShell => ("lock-shell", "MEDIA_LOCK_SHELL", true),
        ShellKind::None => return Shell::attach(),
    };
    let binary = env::var(var).unwrap_or_else(|_| name.to_owned());
    let mut builder = Shell::builder(&binary, config);
    if gpu {
        builder = builder.env("ATRIA_RENDERER", "gpu");
    }
    // the programs the shell starts read the settings in the config home's keyfile
    builder = builder.env("GSETTINGS_BACKEND", "keyfile");
    if let Some(policy) = input_method.filter(|_policy| kind == ShellKind::Atria) {
        builder = builder.env("ATRIA_INPUT_METHOD", policy);
    }
    // the session's fresh home, where the runner put the wallpaper, rather than a directory of the
    // shell's own
    if let Ok(home) = env::var("HOME") {
        builder = builder.env("HOME", home);
    }
    if let Some(config_home) = config_home {
        builder = builder.env("XDG_CONFIG_HOME", config_home.to_string_lossy());
    }
    if config_first {
        builder = builder.config_as_first_argument();
    }
    builder.start()
}

/// The prefix of a recording's frame directory in the output directory.
const FRAMES: &str = ".frames-";

/// Removes the frame directories an aborted run left.
fn remove_stale_frames(out: &Path) {
    let Ok(entries) = fs::read_dir(out) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(FRAMES) {
            drop(fs::remove_dir_all(entry.path()));
        }
    }
}

fn names_differ(plans: &[Plan]) -> Result<(), String> {
    for (at, plan) in plans.iter().enumerate() {
        if plans
            .iter()
            .skip(at + 1)
            .any(|other| other.capture.name == plan.capture.name)
        {
            return Err(format!("capture {} appears twice", plan.capture.name));
        }
    }
    Ok(())
}

/// The config to run: the example's own, or, when the flow sets keys, a copy whose `settings.toml`
/// has them, so that the example's files never change.
fn with_settings(
    example: PathBuf,
    settings: toml::Table,
    session: &Session,
) -> Result<PathBuf, String> {
    if settings.is_empty() {
        return Ok(example);
    }
    let copy = session.dir().join("media-example");
    copy_config(&example, &copy)?;
    merge_into(&copy, settings)?;
    Ok(copy)
}

/// Stages the examples `names` of the directory `examples` at `~/atria/examples/NAME`, each with the
/// `[settings]` of its own `media.toml` merged in.
fn stage(examples: &Path, names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let home = env::var("HOME").map_err(|_error| "HOME is not set".to_owned())?;
    for name in names {
        let from = examples.join(name);
        let file = from.join("media.toml");
        let text =
            fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        let flow = Flow::load(&text).map_err(|error| format!("{}: {error}", file.display()))?;
        let to = Path::new(&home).join("atria/examples").join(name);
        copy_config(&from, &to)?;
        merge_into(&to, flow.settings)?;
    }
    Ok(())
}

/// Sets the keys of `settings` over the `settings.toml` of the config at `dir`.
fn merge_into(dir: &Path, settings: toml::Table) -> Result<(), String> {
    let file = dir.join("settings.toml");
    let base = fs::read_to_string(&file).unwrap_or_default();
    fs::write(&file, merge_settings(&base, settings)?)
        .map_err(|error| format!("{}: {error}", file.display()))
}

/// A copy of the config `from` at `to`, without the media's own files.
fn copy_config(from: &Path, to: &Path) -> Result<(), String> {
    let wrap = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    fs::create_dir_all(to).map_err(|error| wrap(to, error))?;
    for entry in fs::read_dir(from).map_err(|error| wrap(from, error))? {
        let entry = entry.map_err(|error| wrap(from, error))?;
        let name = entry.file_name();
        if name == "media" || name == "media.toml" {
            continue;
        }
        let target = to.join(&name);
        if entry.path().is_dir() {
            copy_config(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(|error| wrap(&target, error))?;
        }
    }
    Ok(())
}

/// The GTK settings file that names the icon theme, in a config home of its own.
fn write_theme(config_home: &Path, theme: &str) -> Result<(), String> {
    let dir = config_home.join("gtk-3.0");
    fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    fs::write(
        dir.join("settings.ini"),
        format!("[Settings]\ngtk-icon-theme-name={theme}\n"),
    )
    .map_err(|error| error.to_string())
}

/// Where the pointer rests between captures: the output's bottom right corner, which no window
/// of the examples covers.
fn pointer_rest((x, y, width, height): Bounds) -> (i32, i32) {
    (x + width - 1, y + height - 1)
}

/// The id `notify-send -p` printed.
fn sent_id(output: &str) -> Option<u32> {
    output.trim().parse().ok()
}

/// The commands to run for a notification's buttons: the button's key and a program with its arguments.
type Actions = Mutex<Vec<(String, Vec<String>)>>;

/// Runs the command registered for each key the notification's sender prints.
fn run_on_action(mut reader: BufReader<std::process::ChildStdout>, actions: &Actions) {
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
        let key = line.trim();
        let command = actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(wanted, _command)| wanted == key)
            .map(|(_key, command)| command.clone());
        if let Some((program, args)) = command.as_ref().and_then(|command| command.split_first()) {
            drop(
                Command::new(program)
                    .args(args)
                    .stdin(Stdio::null())
                    .status(),
            );
        }
        line.clear();
    }
}

/// A child process that ends with its owner, by its handle.
struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// A notification a step sent.
struct Sent {
    id: u32,
    app: String,
    summary: String,
    body: String,
    icon: String,
}

impl Sent {
    /// The arguments of the `notify-send` that replaces the notification by itself with a timeout
    /// of a millisecond: it expires, as it would have, and stays in the history, but no banner
    /// is left for the next capture.
    fn expiring(&self) -> Vec<String> {
        let mut args = ["-r", &self.id.to_string(), "-a", &self.app, "-t", "1"]
            .map(str::to_owned)
            .to_vec();
        if !self.icon.is_empty() {
            args.extend(["-i".to_owned(), self.icon.clone()]);
        }
        args.extend([self.summary.clone(), self.body.clone()]);
        args
    }
}

/// Runs `action`, turning a panic of the kit into the error it carried.
fn guarded<T>(action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match panic::catch_unwind(AssertUnwindSafe(action)) {
        Ok(done) => done,
        Err(_) => Err(PANIC.lock().unwrap_or_else(PoisonError::into_inner).clone()),
    }
}

fn report(plan: &Plan, scale: u32, made: &Result<Made, String>, took: Duration) {
    let name = &plan.capture.name;
    match made {
        Ok(made) => println!(
            "ok    {name} @{scale}x  {}x{}  {} frame(s)  {} bytes  {:.1}s  gap {:.1}/{:.1} ms",
            made.width,
            made.height,
            made.frames,
            made.bytes,
            took.as_secs_f64(),
            made.interval_ms.0,
            made.interval_ms.1
        ),
        Err(error) => println!("FAIL  {name} @{scale}x  {error}"),
    }
}

fn result(plan: &Plan, scale: u32, made: Result<Made, String>) -> serde_json::Value {
    let kind = match plan.capture.kind {
        Kind::Shot => "shot",
        Kind::Gif => "gif",
        Kind::Video => "video",
    };
    match made {
        Ok(made) => json!({
            "name": plan.capture.name, "kind": kind, "scale": scale, "ok": true,
            "file": made.file, "width": made.width, "height": made.height,
            "frames": made.frames, "bytes": made.bytes,
        }),
        Err(error) => json!({
            "name": plan.capture.name, "kind": kind, "scale": scale, "ok": false, "error": error,
        }),
    }
}

impl Run<'_> {
    /// Makes one capture, then brings the shell back to rest whatever happened, and reports it.
    fn one(&self, plan: &Plan, between: &[Step]) -> serde_json::Value {
        let started = Instant::now();
        self.pace.set(if plan.capture.kind.records() {
            self.flow_pace
        } else {
            1.0
        });
        let made = guarded(|| self.arrange(plan))
            .and_then(|()| guarded(|| self.rest_pointer(plan)))
            .and_then(|()| guarded(|| self.capture(plan)));
        // a banner of this capture is not in the next one's picture
        self.end_notifications();
        let rest = guarded(|| self.steps(between));
        let made = made.and_then(|made| rest.map(|()| made));
        report(plan, self.scale, &made, started.elapsed());
        result(plan, self.scale, made)
    }

    /// Replaces the session's demo windows with the ones the capture names, when they differ from
    /// the ones the last capture had. A later capture can't get the demo windows back.
    fn arrange(&self, plan: &Plan) -> Result<(), String> {
        let name = &plan.capture.name;
        let Some(wanted) = &plan.capture.windows else {
            return if self.arranged.borrow().is_some() {
                Err(format!(
                    "capture {name} wants the session's demo windows, which an earlier capture replaced: list it before"
                ))
            } else {
                Ok(())
            };
        };
        if self.arranged.borrow().as_ref() == Some(wanted) {
            return Ok(());
        }
        // `kill` fails when no window is left
        drop(self.session.try_swaymsg(&["[app_id=\".*\"]", "kill"]));
        self.wait_for_windows(0, true)?;
        let work = env::var("MEDIA_WORK").map_err(|_error| "MEDIA_WORK is not set".to_owned())?;
        let home = env::var("HOME").map_err(|_error| "HOME is not set".to_owned())?;
        for (at, window) in wanted.iter().enumerate() {
            let words = apps::window_words(window, Path::new(&work), Path::new(&home))
                .ok_or_else(|| format!("no window called {window}"))?;
            let Some((program, args)) = words.split_first() else {
                continue;
            };
            let mut command = Command::new(program);
            command.args(args);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|error| format!("starting {window}: {error}"))?;
            self.wait_for_windows(at + 1, false)?;
        }
        if wanted.iter().any(|window| window == "foot") {
            self.session.try_swaymsg(&["[app_id=foot]", "focus"])?;
        }
        *self.arranged.borrow_mut() = Some(wanted.clone());
        self.settle()
    }

    /// Waits until the session has `count` windows with an app id (`exactly`), or at least so many.
    fn wait_for_windows(&self, count: usize, exactly: bool) -> Result<(), String> {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            // this process runs in the session: its environment names the compositor
            let now = Command::new("swaymsg")
                .args(["-t", "get_tree"])
                .output()
                .ok()
                .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output.stdout).ok())
                .map_or(0, |tree| driver::app_windows(&tree));
            if if exactly { now == count } else { now >= count } {
                return Ok(());
            }
            if Instant::now() > until {
                return Err(format!("{count} windows did not show within 30 s"));
            }
            pause(Duration::from_millis(150));
        }
    }

    fn locator(&self, namespace: &str, target: &Target) -> Locator {
        let window = self.shell.window(namespace);
        match target {
            Target::Id(id) => window.id(id),
            Target::Label(label) => window.label(label),
            Target::Role(role) => window.role(role),
            Target::LabelRole(label, role) => window.label(label).with_role(role),
        }
    }

    /// Glides the pointer to a point of the layout, drawn in every frame on the way.
    fn glide_to(&self, to: (i32, i32), millis: Option<u64>) {
        let pointer = self.session.pointer();
        let from = Pointer::position().unwrap_or_else(|| {
            let rest = pointer_rest(self.session.output_rect());
            pointer.move_to(rest.0, rest.1);
            rest
        });
        let (left, top, width, height) = self.session.output_rect();
        // the curve may bulge past the edge of the layout, where the pointer cannot go
        let inside = |at: (i32, i32)| {
            (
                at.0.clamp(left, left + width - 1),
                at.1.clamp(top, top + height - 1),
            )
        };
        let (from, to) = (inside(from), inside(to));
        let glide = Glide::new(from, to, millis).faster(self.pace.get());
        if glide.is_still() {
            if from != to {
                pointer.move_to(to.0, to.1);
            }
            self.pointer.set(Some(to));
            return;
        }
        let (started, mut last) = (Instant::now(), from);
        loop {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let at = inside(glide.at(elapsed));
            if at != last {
                pointer.move_to(at.0, at.1);
                self.pointer.set(Some(at));
                last = at;
            }
            if elapsed >= glide.millis {
                break;
            }
            pause(GLIDE_TICK);
        }
    }

    /// Brings the pointer onto a place: a glide to a point, or to the centre of an element that
    /// holds still, where the kit then checks the window felt it.
    fn reach(&self, place: &Place, millis: Option<u64>) {
        match place {
            Place::Point(x, y) => self.glide_to((*x, *y), millis),
            Place::Element(namespace, target) => {
                self.locator(namespace, target)
                    .hover_via(0.5, 0.5, &|to| self.glide_to(to, millis));
            }
        }
    }

    /// Waits `duration` at the capture's pace.
    fn beat(&self, duration: Duration) {
        pause(faster(duration, self.pace.get()));
    }

    fn click(&self, place: &Place, button: Button) {
        self.reach(place, None);
        self.beat(DWELL);
        let pointer = self.session.pointer();
        pointer.press(button);
        self.beat(PRESS);
        pointer.release(button);
    }

    /// Moves a pointer that an earlier capture left on an element off the shell's windows, so that
    /// its hover and tooltip are not in this capture's picture, which a step of its own raises
    /// again. A capture with no shell has no windows of the kit's to rest.
    fn rest_pointer(&self, plan: &Plan) -> Result<(), String> {
        let target = pointer_rest(self.session.output_rect());
        if plan.capture.shell == ShellKind::None
            || Pointer::position().is_none_or(|at| at == target)
        {
            return Ok(());
        }
        self.session.pointer().move_to(target.0, target.1);
        self.pointer.set(Some(target));
        self.settle()
    }

    /// Waits until a window has drawn, then until none has for [`REST`]: a grab before the shell's
    /// first frame fails.
    fn settle(&self) -> Result<(), String> {
        let drawn = || {
            self.shell
                .stats()
                .windows
                .iter()
                .map(|window| window.frames.drawn)
                .sum::<u64>()
        };
        let deadline = Instant::now() + SETTLE_WITHIN;
        while drawn() == 0 {
            if Instant::now() >= deadline {
                return Err(format!("no window drew within {SETTLE_WITHIN:?}"));
            }
            pause(Duration::from_millis(50));
        }
        let (mut last, mut since) = (drawn(), Instant::now());
        loop {
            pause(Duration::from_millis(50));
            let now = drawn();
            if now != last {
                (last, since) = (now, Instant::now());
            } else if since.elapsed() >= REST {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("a window kept drawing for {SETTLE_WITHIN:?}"));
            }
        }
    }

    /// Waits until a shell answers, then until it has drawn and rests.
    fn wait_up(&self) -> Result<(), String> {
        let deadline = Instant::now() + SETTLE_WITHIN;
        while !self.shell.up() {
            if Instant::now() >= deadline {
                return Err(format!("no shell answered within {SETTLE_WITHIN:?}"));
            }
            pause(Duration::from_millis(50));
        }
        self.settle()
    }

    /// Waits until no shell answers.
    fn wait_gone(&self) -> Result<(), String> {
        let deadline = Instant::now() + SETTLE_WITHIN;
        while self.shell.up() {
            if Instant::now() >= deadline {
                return Err(format!("the shell still answered after {SETTLE_WITHIN:?}"));
            }
            pause(Duration::from_millis(50));
        }
        Ok(())
    }

    fn steps(&self, steps: &[Step]) -> Result<(), String> {
        steps.iter().try_for_each(|step| self.step(step))
    }

    /// The steps a hand does with the pointer.
    fn pointer_step(&self, step: &Step) {
        match step {
            Step::Move(place, millis) => self.reach(place, *millis),
            Step::Click(place) => self.click(place, Button::Left),
            Step::RightClick(place) => self.click(place, Button::Right),
            Step::Hover(place, millis) => {
                self.reach(place, None);
                self.beat(Duration::from_millis(*millis));
            }
            Step::Scroll(place, notches) => {
                self.reach(place, None);
                self.beat(DWELL);
                for _ in 0..notches.unsigned_abs() {
                    self.session.pointer().scroll(notches.signum());
                    self.beat(NOTCH);
                }
            }
            Step::Drag(from, to) => {
                self.reach(from, None);
                self.beat(DWELL);
                self.session.pointer().press(Button::Left);
                self.beat(PRESS);
                self.reach(to, None);
                self.beat(PRESS);
                self.session.pointer().release(Button::Left);
            }
            _ => {}
        }
    }

    fn step(&self, step: &Step) -> Result<(), String> {
        match step {
            Step::Call(name, args) => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                self.shell.call(name, &args);
            }
            Step::Show(namespace, argument) => self.shell.show_with(namespace, argument),
            Step::Hide(namespace) => self.shell.hide(namespace),
            Step::Move(..)
            | Step::Click(_)
            | Step::RightClick(_)
            | Step::Hover(..)
            | Step::Scroll(..)
            | Step::Drag(..) => self.pointer_step(step),
            Step::Type(text) => self.shell.keyboard().type_text(text),
            Step::SlowType(millis, text) => {
                let mut buffer = [0; 4];
                for (character, after) in text.chars().zip(typing_pauses(*millis, text)) {
                    self.shell
                        .keyboard()
                        .type_text(character.encode_utf8(&mut buffer));
                    self.beat(Duration::from_millis(after));
                }
            }
            Step::Key(keys) | Step::Chord(keys) => {
                self.captions.borrow_mut().push(Caption {
                    at: Instant::now(),
                    text: caption_text(keys),
                });
                if matches!(step, Step::Key(_)) {
                    self.shell.keyboard().key(keys);
                } else {
                    self.shell.keyboard().chord(keys);
                }
            }
            Step::Wait(millis) => self.beat(Duration::from_millis(*millis)),
            Step::Settle => self.settle()?,
            Step::WaitUp => self.wait_up()?,
            Step::WaitGone => self.wait_gone()?,
            Step::PointerOff => {
                self.pointer.hide();
                return Ok(());
            }
            Step::Elements(namespace) => {
                for element in self.shell.window(namespace).elements()? {
                    eprintln!(
                        "  {} id={:?} label={:?} at {},{} {}x{}{}",
                        element.role,
                        element.id,
                        element.label,
                        element.x,
                        element.y,
                        element.width,
                        element.height,
                        if element.popup { " popup" } else { "" }
                    );
                }
            }
            Step::Fakes(args) => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                fakes(&args);
            }
            Step::Sway(args, quiet) => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let done = self.session.try_swaymsg(&args);
                if !quiet {
                    done?;
                }
                // a new mode makes the windows draw again
                if args.first() == Some(&"output") {
                    self.settle()?;
                }
            }
            Step::Notify {
                app,
                summary,
                body,
                icon,
                actions,
            } => self.notify(app, summary, body, icon, actions)?,
            Step::Copy(text) => {
                let copied = Command::new("wl-copy")
                    .args(["--", text])
                    .stdin(Stdio::null())
                    .status()
                    .map_err(|error| format!("running wl-copy: {error}"))?;
                copied
                    .success()
                    .ok_or_else(|| format!("wl-copy: {copied}"))?;
            }
            Step::WhenAction(key, command) => self
                .on_action
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((key.clone(), command.clone())),
            Step::Record | Step::Stop => {}
        }
        self.pointer.set(Pointer::position());
        Ok(())
    }

    /// Sends a notification. With actions `notify-send` stays until the banner closes, so it runs
    /// on, with its id read from its first line, until the capture ends.
    fn notify(
        &self,
        app: &str,
        summary: &str,
        body: &str,
        icon: &str,
        actions: &[(String, String)],
    ) -> Result<(), String> {
        let mut command = Command::new("notify-send");
        command.args(["-p", "-a", app]);
        if !icon.is_empty() {
            command.args(["-i", icon]);
        }
        for (key, label) in actions {
            command.arg("-A").arg(format!("{key}={label}"));
        }
        let mut child = command
            .args([summary, body])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map(Held)
            .map_err(|error| format!("running notify-send: {error}"))?;
        let mut printed = String::new();
        let mut reader = child.0.stdout.take().map(BufReader::new);
        if let Some(reader) = reader.as_mut() {
            reader
                .read_line(&mut printed)
                .map_err(|error| format!("reading notify-send: {error}"))?;
        }
        if actions.is_empty() {
            let status = child
                .0
                .wait()
                .map_err(|error| format!("notify-send: {error}"))?;
            if !status.success() {
                return Err(format!("notify-send: {status}"));
            }
        } else {
            self.holding.borrow_mut().push(child);
            // the pressed button's key is the next line; the pipe closes when the capture ends
            if let Some(reader) = reader {
                let actions = Arc::clone(&self.on_action);
                std::thread::spawn(move || run_on_action(reader, &actions));
            }
        }
        if let Some(id) = sent_id(&printed) {
            self.notified.borrow_mut().push(Sent {
                id,
                app: app.to_owned(),
                summary: summary.to_owned(),
                body: body.to_owned(),
                icon: icon.to_owned(),
            });
        }
        Ok(())
    }

    /// Lets the notifications the steps sent expire, so that no banner is in the next capture's
    /// picture. The service lets only the sender close one, and `notify-send` is gone by then;
    /// it lets another connection of the same application replace one.
    fn end_notifications(&self) {
        self.holding.borrow_mut().clear();
        for sent in self.notified.take() {
            drop(
                Command::new("notify-send")
                    .args(sent.expiring())
                    .stdin(Stdio::null())
                    .status(),
            );
        }
    }

    fn file(&self, plan: &Plan, extension: &str) -> (String, PathBuf) {
        let suffix = if self.scale == 1 {
            String::new()
        } else {
            format!("@{}x", self.scale)
        };
        let file = format!("{}{suffix}.{extension}", plan.capture.name);
        let path = self.out.join(&file);
        (file, path)
    }

    fn capture(&self, plan: &Plan) -> Result<Made, String> {
        match plan.capture.kind {
            Kind::Shot => self.shot(plan),
            Kind::Gif | Kind::Video => self.gif(plan),
        }
    }

    /// Checks the placement and finds the crop.
    fn aim(&self, plan: &Plan) -> Result<Bounds, String> {
        if plan.capture.shell == ShellKind::None {
            // no shell of the kit's to ask: the whole output
            return Ok(self.session.output_rect());
        }
        check::placement(self.shell)?;
        // read live: a capture may resize the output
        check::crop(
            self.shell,
            &plan.crop,
            plan.capture.margin,
            self.session.output_rect(),
        )
    }

    fn shot(&self, plan: &Plan) -> Result<Made, String> {
        self.steps(&plan.steps)?;
        let region = self.aim(plan)?;
        let (file, path) = self.file(plan, "png");
        let done = Command::new("grim")
            .arg("-g")
            .arg(format!(
                "{},{} {}x{}",
                region.0, region.1, region.2, region.3
            ))
            .args(["-s", &self.scale.to_string()])
            .arg(&path)
            .stdin(Stdio::null())
            .status()
            .map_err(|error| format!("running grim: {error}"))?;
        if !done.success() {
            return Err(format!("grim: {done}"));
        }
        let header = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let dimension = |at: usize| {
            header
                .get(at..at + 4)
                .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
                .map(u32::from_be_bytes)
                .ok_or_else(|| format!("{} is no PNG", path.display()))
        };
        Ok(Made {
            file,
            width: dimension(16)?,
            height: dimension(20)?,
            frames: 1,
            bytes: header.len() as u64,
            interval_ms: (0.0, 0.0),
        })
    }

    fn gif(&self, plan: &Plan) -> Result<Made, String> {
        let video = plan.capture.kind == Kind::Video;
        let (file, path) = self.file(plan, if video { "mp4" } else { "gif" });
        let frames = self.out.join(format!("{FRAMES}{}", plan.capture.name));
        let mut recorder: Option<Recorder> = None;
        let mut made = None;
        let walked = plan.steps.iter().try_for_each(|step| match step {
            Step::Record => {
                self.captions.borrow_mut().clear();
                let region = self.aim(plan)?;
                recorder = Some(Recorder::start(
                    &frames,
                    region,
                    self.scale,
                    Arc::clone(&self.pointer),
                    Encoding {
                        fps: plan.capture.fps,
                        budget: plan.capture.budget,
                        mp4: plan.capture.mp4,
                        video,
                    },
                )?);
                Ok(())
            }
            Step::Stop => {
                if plan.capture.shell != ShellKind::None {
                    check::placement(self.shell)?;
                }
                let recorder = recorder.take().ok_or("stop without record")?;
                made = Some(recorder.stop(&path, &self.captions.take())?);
                Ok(())
            }
            other => self.step(other),
        });
        if let Some(recorder) = recorder.take() {
            recorder.abort();
        }
        walked?;
        let made = made.ok_or("the gif was not made")?;
        Ok(Made {
            file,
            width: made.width,
            height: made.height,
            frames: made.frames,
            bytes: made.bytes,
            interval_ms: made.interval_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_rests_in_the_corner_of_the_output() {
        assert_eq!(pointer_rest((0, 0, 1920, 1080)), (1919, 1079));
        assert_eq!(pointer_rest((1920, 0, 1280, 720)), (3199, 719));
    }

    #[test]
    fn the_id_notify_send_prints_is_the_notification_the_capture_ends() {
        assert_eq!(sent_id("42\n"), Some(42));
        assert_eq!(sent_id(""), None);
        assert_eq!(sent_id("no id"), None);
        let sent = Sent {
            id: 42,
            app: "Mail".into(),
            summary: "Ada".into(),
            body: "Notes".into(),
            icon: String::new(),
        };
        assert_eq!(
            sent.expiring(),
            ["-r", "42", "-a", "Mail", "-t", "1", "Ada", "Notes"]
        );
    }
}
