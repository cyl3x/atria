//! Starting and stopping a session.

use std::fs;
use std::os::unix::fs::DirBuilderExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::compositor::{Compositor, is_socket};
use crate::env::Environment;
use crate::error::Error;
use crate::procs::{Spawned, nap, spawn, terminate};
use crate::session::Session;
use crate::sessions::keep_kb;

const SESSION_BUS: &str = include_str!("files/session-bus.conf");
const SYSTEM_BUS: &str = include_str!("files/system-bus.conf");
const PIPEWIRE: &str = include_str!("files/pipewire.conf");
const SWAY: &str = include_str!("files/sway.conf");
const HYPRLAND_LUA: &str = include_str!("files/hyprland.lua");
const HYPRLAND_STACK: &str = include_str!("files/hyprland-stack.sh");
const NIRI_KDL: &str = include_str!("files/niri.kdl");
const NIRI_STACK: &str = include_str!("files/niri-stack.sh");
const SANDBOX: &str = include_str!("files/sandbox.sh");

/// One poll of a wait: the compositor and PipeWire are given 10 s in these.
pub(crate) const TICK: Duration = Duration::from_millis(100);
pub(crate) const TICKS: u32 = 100;
/// The files `stop` removes: what only a running session needs.
const RUNNING_ONLY: [&str; 14] = [
    "runtime",
    "env",
    "sway.env",
    "sway.pid",
    "pipewire.pid",
    "keyboard.pid",
    "state",
    "short-runtime",
    "hyprland.pid",
    "hypr.sig",
    "niri.pid",
    "niri.sock",
    "home",
    "keep",
];
/// How long a nested compositor's runtime directory may be: its socket paths add 90 bytes to it,
/// and a socket path is at most 107.
const SHORT_RUNTIME_MAX: usize = 17;

/// The render node a session uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gpu {
    /// The first `/dev/dri/renderD*`.
    First,
    Node(PathBuf),
}

/// What `start` takes.
#[derive(Clone, Debug)]
pub struct StartOptions {
    pub compositor: Compositor,
    /// The scale of every output; must be positive.
    pub scale: f64,
    /// How many outputs of 1920x1080; at least one.
    pub outputs: u32,
    /// Render sway on a GPU render node (Hyprland and niri always do, on the first one by default).
    pub gpu: Option<Gpu>,
    /// Set by the caller to end a start in progress: it stops what it started and returns
    /// [`Error::Interrupted`].
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            compositor: Compositor::Sway,
            scale: 1.0,
            outputs: 1,
            gpu: None,
            cancel: None,
        }
    }
}

/// What the options resolve to on this machine.
struct Plan {
    gpu: Option<PathBuf>,
    /// The binary of the nested compositor: Hyprland or niri.
    nested: Option<PathBuf>,
    labwc: Option<PathBuf>,
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// A program on the `PATH`.
pub(crate) fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

fn first_render_node() -> Option<PathBuf> {
    let mut nodes: Vec<PathBuf> = fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        .map(|entry| entry.path())
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

fn is_char_device(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    fs::metadata(path).is_ok_and(|meta| meta.file_type().is_char_device())
}

fn is_render_node(path: &Path) -> bool {
    path.parent() == Some(Path::new("/dev/dri"))
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("renderD"))
        && is_char_device(path)
}

impl Plan {
    fn resolve(options: &StartOptions) -> Result<Self, Error> {
        if !(options.scale.is_finite() && options.scale > 0.0) {
            return Err(Error::invalid("start: --scale needs a positive factor"));
        }
        if options.outputs == 0 {
            return Err(Error::invalid(
                "start: --outputs needs a count of at least 1",
            ));
        }
        let mut gpu = match &options.gpu {
            None => None,
            Some(Gpu::First) => first_render_node(),
            Some(Gpu::Node(node)) => Some(node.clone()),
        };
        if options.gpu.is_some() && !gpu.as_deref().is_some_and(is_char_device) {
            return Err(Error::invalid("start: no render node for --gpu"));
        }
        if options.compositor == Compositor::Sway {
            return Ok(Self {
                gpu,
                nested: None,
                labwc: None,
            });
        }
        let find = |variable: &str, program: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| !path.as_os_str().is_empty())
                .or_else(|| which(program))
        };
        let (flag, variable, program) = match options.compositor {
            Compositor::Niri => ("--niri", "ATRIA_NIRI", "niri"),
            _ => ("--hyprland", "ATRIA_HYPRLAND", "Hyprland"),
        };
        let nested = find(variable, program)
            .filter(|path| is_executable(path))
            .ok_or_else(|| {
                Error::MissingTool(format!(
                    "start {flag}: no {program}, set {variable} or put it on the PATH"
                ))
            })?;
        let labwc = find("ATRIA_LABWC", "labwc")
            .filter(|path| is_executable(path))
            .ok_or_else(|| {
                Error::MissingTool(format!(
                    "start {flag}: no labwc, set ATRIA_LABWC or put it on the PATH"
                ))
            })?;
        if gpu.is_none() {
            gpu = first_render_node();
        }
        // a render node and nothing else: a card is the live desktop's display
        let node = gpu.filter(|node| is_render_node(node)).ok_or_else(|| {
            Error::invalid(format!(
                "start {flag}: needs a render node (/dev/dri/renderD*), not {}",
                options
                    .gpu
                    .as_ref()
                    .and_then(|gpu| match gpu {
                        Gpu::Node(node) => Some(node.display().to_string()),
                        Gpu::First => None,
                    })
                    .unwrap_or_else(|| "none".to_owned())
            ))
        })?;
        if options.compositor == Compositor::Hyprland
            && !nested
                .parent()
                .is_some_and(|dir| is_executable(&dir.join("hyprctl")))
        {
            return Err(Error::MissingTool(format!(
                "start --hyprland: no hyprctl beside {}",
                nested.display()
            )));
        }
        if options.compositor == Compositor::Niri && options.outputs != 1 {
            return Err(Error::invalid(
                "start --niri: niri nested has one output, so --outputs must be 1",
            ));
        }
        Ok(Self {
            gpu: Some(node),
            nested: Some(nested),
            labwc: Some(labwc),
        })
    }
}

/// Whether `path` is a runtime directory `start` makes for Hyprland: `/tmp/ahy.` and six more.
pub fn is_short_runtime(path: &Path) -> bool {
    path.to_str()
        .and_then(|text| text.strip_prefix("/tmp/ahy."))
        .is_some_and(|rest| rest.len() == 6 && !rest.contains('/'))
}

/// Whether Hyprland's socket paths fit under `path`: they add 90 bytes, and a socket path is at
/// most 107.
pub fn short_runtime_fits(path: &Path) -> bool {
    path.as_os_str().len() <= SHORT_RUNTIME_MAX
}

/// Removes the short runtime directory the session at `dir` recorded; only what `start` made.
pub(crate) fn remove_short_runtime(dir: &Path) {
    let Ok(text) = fs::read_to_string(dir.join("short-runtime")) else {
        return;
    };
    let short = PathBuf::from(text.trim_end_matches('\n'));
    if is_short_runtime_dir(&short) {
        drop(fs::remove_dir_all(&short));
    }
}

fn is_short_runtime_dir(path: &Path) -> bool {
    is_short_runtime(path) && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn remove_any(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => drop(fs::remove_dir_all(path)),
        Ok(_) => drop(fs::remove_file(path)),
        Err(_) => {}
    }
}

fn write(path: &Path, text: &str) -> Result<(), Error> {
    fs::write(path, text).map_err(|error| Error::io(path.display().to_string(), error))
}

fn render(template: &str, dir: &Path, scale: f64) -> String {
    template
        .replace("@DIR@", &dir.display().to_string())
        .replace("@SCALE@", &scale.to_string())
}

/// What a start in progress shares between its steps.
struct Startup<'a> {
    options: &'a StartOptions,
    plan: &'a Plan,
    env: Environment,
}

impl Startup<'_> {
    fn cancelled(&self) -> Result<(), Error> {
        if self
            .options
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            Err(Error::Interrupted)
        } else {
            Ok(())
        }
    }

    fn wait(
        &self,
        ticks: u32,
        ready: impl FnMut() -> bool,
        alive: impl Fn() -> bool,
        exited: impl FnOnce() -> Error,
        timed_out: impl FnOnce() -> Error,
    ) -> Result<(), Error> {
        wait_until(
            self.options.cancel.as_deref(),
            ticks,
            ready,
            alive,
            exited,
            timed_out,
        )
    }
}

/// Polls `ready` every 100 ms, `ticks` times. A process that ends meanwhile (`alive` is false), the
/// time and a cancel end the wait with their errors.
pub(crate) fn wait_until(
    cancel: Option<&AtomicBool>,
    ticks: u32,
    mut ready: impl FnMut() -> bool,
    alive: impl Fn() -> bool,
    exited: impl FnOnce() -> Error,
    timed_out: impl FnOnce() -> Error,
) -> Result<(), Error> {
    let mut polled = 0;
    while !ready() {
        if !alive() {
            return Err(exited());
        }
        polled += 1;
        if polled >= ticks {
            return Err(timed_out());
        }
        nap(TICK);
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(Error::Interrupted);
        }
    }
    Ok(())
}

impl Compositor {
    /// Starts the compositor and waits until it answers; records the session's `env`.
    fn start(self, session: &Session, startup: &Startup<'_>) -> Result<(), Error> {
        match self {
            Self::Sway => start_sway(session, startup),
            Self::Hyprland => start_hyprland(session, startup),
            Self::Niri => start_niri(session, startup),
        }
    }
}

fn log_file(path: &Path) -> Result<fs::File, Error> {
    fs::File::create(path).map_err(|error| Error::io(path.display().to_string(), error))
}

/// `command` in the background with its output in `log`, in a process group of its own so that a
/// signal at the caller's terminal does not reach it.
pub(crate) fn background(command: &mut Command, log: &Path) -> Result<Spawned, Error> {
    let out = log_file(log)?;
    let err = out
        .try_clone()
        .map_err(|error| Error::io(log.display().to_string(), error))?;
    command
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0);
    spawn(command)
}

fn start_sway(session: &Session, startup: &Startup<'_>) -> Result<(), Error> {
    let dir = session.dir();
    let log = dir.join("log/sway.log");
    let mut command = Command::new("sway");
    command.arg("-c").arg(dir.join("sway.conf"));
    startup.env.apply(&mut command);
    command
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("WLR_HEADLESS_OUTPUTS", startup.options.outputs.to_string());
    // still offscreen: the headless backend only renders on the node, so clients get its dmabuf
    // feedback
    if let Some(node) = &startup.plan.gpu {
        command
            .env("WLR_RENDERER", "gles2")
            .env("WLR_RENDER_DRM_DEVICE", node);
    }
    let sway = background(&mut command, &log)?;
    write(&dir.join("sway.pid"), &format!("{}\n", sway.pid))?;
    let sway_env = dir.join("sway.env");
    startup.wait(
        TICKS,
        || fs::metadata(&sway_env).is_ok_and(|meta| meta.len() > 0),
        || !sway.exited(),
        || Error::Exited {
            what: "sway".into(),
            log: log.clone(),
            output: String::new(),
        },
        || Error::TimedOut {
            message: "sway did not come up within 10 s".into(),
            log: log.clone(),
        },
    )?;
    let mut recorded = String::new();
    for line in fs::read_to_string(&sway_env).unwrap_or_default().lines() {
        if line.starts_with("WAYLAND_DISPLAY=") || line.starts_with("SWAYSOCK=") {
            recorded.push_str(line);
            recorded.push('\n');
        }
    }
    write(&dir.join("env"), &recorded)
}

/// The sandbox of a nested session: user, mount and PID namespaces, running the `stack` script on
/// `config`. A clean environment: the compositors get nothing of the session's buses or the
/// caller's display. `binary` is named `variable` there.
fn sandbox_command(
    session: &Session,
    (variable, binary): (&str, &Path),
    (stack, config): (&str, &str),
    labwc: &Path,
    node: &Path,
    runtime: &Path,
) -> Command {
    let dir = session.dir();
    let hyprctl_dir = binary.parent().filter(|_| variable == "HYPRLAND_BIN");
    let path = session
        .path(hyprctl_dir)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let mut command = Command::new("unshare");
    command
        .env_clear()
        .env("PATH", path)
        .env("ATRIA_TEST_HEADLESS", dir)
        .env("ATRIA_TEST_COMPOSITOR", "1")
        .env("SESSION", dir)
        .env("RUNTIME", runtime)
        .env("NODE", node)
        .env("OUTER_UID", rustix::process::getuid().as_raw().to_string())
        .env("OUTER_GID", rustix::process::getgid().as_raw().to_string())
        .env("LOGDIR", dir.join("log"))
        .env(variable, binary)
        .env("LABWC_BIN", labwc)
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--pid",
            "--fork",
            "--kill-child",
            "--mount-proc",
            "bash",
        ])
        .arg(dir.join("sandbox.sh"))
        .arg(dir)
        .arg("bash")
        .arg(dir.join(stack))
        .arg(dir.join(config));
    command
}

fn start_hyprland(session: &Session, startup: &Startup<'_>) -> Result<(), Error> {
    let dir = session.dir();
    let (Some(hyprland), Some(labwc), Some(node), Some(runtime)) = (
        &startup.plan.nested,
        &startup.plan.labwc,
        &startup.plan.gpu,
        session.short_runtime(),
    ) else {
        return Err(Error::invalid("start --hyprland: no plan"));
    };
    write(&dir.join("sandbox.sh"), SANDBOX)?;
    write(&dir.join("hyprland-stack.sh"), HYPRLAND_STACK)?;
    write(
        &dir.join("hyprland.lua"),
        &render(HYPRLAND_LUA, dir, startup.options.scale),
    )?;
    let sandbox_log = dir.join("log/sandbox.log");
    let hyprland_log = dir.join("log/hyprland.log");
    let mut command = sandbox_command(
        session,
        ("HYPRLAND_BIN", hyprland),
        ("hyprland-stack.sh", "hyprland.lua"),
        labwc,
        node,
        &runtime,
    );
    let sandbox = background(&mut command, &sandbox_log)?;
    write(&dir.join("hyprland.pid"), &format!("{}\n", sandbox.pid))?;
    let signature = dir.join("hypr.sig");
    startup.wait(
        2 * TICKS,
        || fs::metadata(&signature).is_ok_and(|meta| meta.len() > 0),
        || !sandbox.exited(),
        || Error::Sandbox {
            log: sandbox_log.clone(),
            output: fs::read_to_string(&sandbox_log).unwrap_or_default(),
        },
        || Error::TimedOut {
            message: "Hyprland did not come up within 20 s".into(),
            log: sandbox_log.clone(),
        },
    )?;
    let signature = fs::read_to_string(&signature)
        .unwrap_or_default()
        .trim_end_matches('\n')
        .to_owned();
    let hyprctl = hyprland
        .parent()
        .map_or_else(|| PathBuf::from("hyprctl"), |parent| parent.join("hyprctl"));
    write(
        &dir.join("env"),
        &format!(
            "WAYLAND_DISPLAY=wayland-1\nHYPRLAND_INSTANCE_SIGNATURE={signature}\nATRIA_TEST_HYPRCTL={}\n\
             ATRIA_TEST_KEYBOARD_LAYOUTS=us,de\n",
            hyprctl.display()
        ),
    )?;
    startup.wait(
        TICKS,
        || session.running() && is_socket(&runtime.join("wayland-1")),
        || !sandbox.exited(),
        || Error::Exited {
            what: "Hyprland".into(),
            log: hyprland_log.clone(),
            output: String::new(),
        },
        || Error::TimedOut {
            message: "Hyprland does not answer within 10 s".into(),
            log: hyprland_log.clone(),
        },
    )?;
    let ipc = |args: &[&str], what: &str| {
        session
            .ipc(Compositor::Hyprland, args)
            .filter(|output| output.status.success())
            .map(drop)
            .ok_or_else(|| Error::invalid(format!("start: hyprctl {what} failed")))
    };
    // the nested output starts at its parent's size; the monitor rule takes the size on a reload
    ipc(&["reload"], "reload")?;
    for _ in 1..startup.options.outputs {
        ipc(&["output", "create", "headless"], "output create headless")?;
    }
    // the nested seat has no keyboard of its own, and Hyprland gives a surface the keyboard only
    // on a seat that has one
    session.keyboard_hold().map(drop)
}

fn start_niri(session: &Session, startup: &Startup<'_>) -> Result<(), Error> {
    let dir = session.dir();
    let (Some(niri), Some(labwc), Some(node), Some(runtime)) = (
        &startup.plan.nested,
        &startup.plan.labwc,
        &startup.plan.gpu,
        session.short_runtime(),
    ) else {
        return Err(Error::invalid("start --niri: no plan"));
    };
    write(&dir.join("sandbox.sh"), SANDBOX)?;
    write(&dir.join("niri-stack.sh"), NIRI_STACK)?;
    write(
        &dir.join("niri.kdl"),
        &render(NIRI_KDL, dir, startup.options.scale),
    )?;
    let sandbox_log = dir.join("log/sandbox.log");
    let niri_log = dir.join("log/niri.log");
    let mut command = sandbox_command(
        session,
        ("NIRI_BIN", niri),
        ("niri-stack.sh", "niri.kdl"),
        labwc,
        node,
        &runtime,
    );
    let sandbox = background(&mut command, &sandbox_log)?;
    write(&dir.join("niri.pid"), &format!("{}\n", sandbox.pid))?;
    let socket_record = dir.join("niri.sock");
    startup.wait(
        2 * TICKS,
        || fs::metadata(&socket_record).is_ok_and(|meta| meta.len() > 0),
        || !sandbox.exited(),
        || Error::Sandbox {
            log: sandbox_log.clone(),
            output: fs::read_to_string(&sandbox_log).unwrap_or_default(),
        },
        || Error::TimedOut {
            message: "niri did not come up within 20 s".into(),
            log: sandbox_log.clone(),
        },
    )?;
    let socket = fs::read_to_string(&socket_record)
        .unwrap_or_default()
        .trim_end_matches('\n')
        .to_owned();
    write(
        &dir.join("env"),
        &format!(
            "WAYLAND_DISPLAY=wayland-1\nNIRI_SOCKET={socket}\nATRIA_TEST_NIRI={}\n\
             ATRIA_TEST_KEYBOARD_LAYOUTS=us,de\n",
            niri.display()
        ),
    )?;
    startup.wait(
        TICKS,
        || session.running() && is_socket(&runtime.join("wayland-1")),
        || !sandbox.exited(),
        || Error::Exited {
            what: "niri".into(),
            log: niri_log.clone(),
            output: String::new(),
        },
        || Error::TimedOut {
            message: "niri does not answer within 10 s".into(),
            log: niri_log.clone(),
        },
    )?;
    // the nested seat has no keyboard of its own
    session.keyboard_hold().map(drop)
}

impl Session {
    /// Starts the session: its buses, PipeWire and the compositor, and waits until each answers.
    /// Returns the names of the stopped sessions it pruned to keep to `HEADLESS_KEEP_MB`.
    ///
    /// A start that fails, or is cancelled, ends what it had started before it returns the error;
    /// the logs stay.
    pub fn start(&self, options: &StartOptions) -> Result<Vec<String>, Error> {
        let plan = Plan::resolve(options)?;
        // the sandbox's /dev hides what lies under it, the session's directory included
        if options.compositor.nested() && self.dir().starts_with("/dev") {
            return Err(Error::invalid(format!(
                "start: the session's directory {} is under /dev, which the sandbox replaces",
                self.dir().display()
            )));
        }
        if self.running() {
            return Err(Error::AlreadyRunning {
                dir: self.dir().to_path_buf(),
            });
        }
        if !self.pids().is_empty() {
            return Err(Error::LeftOver {
                name: self.name().to_owned(),
            });
        }
        // no process carries the marker: nothing of what is deleted is in use
        remove_short_runtime(self.dir());
        remove_any(self.dir());
        fs::create_dir_all(self.root())
            .map_err(|error| Error::io(self.root().display().to_string(), error))?;
        let pruned = self.prune(keep_kb(std::env::var("HEADLESS_KEEP_MB").ok().as_deref()));
        self.require_free_space()?;
        let outcome = self.bring_up(options, &plan);
        if let Err(error) = outcome {
            // what it had started does not outlive the error
            drop(self.stop());
            return Err(error);
        }
        Ok(pruned)
    }

    fn bring_up(&self, options: &StartOptions, plan: &Plan) -> Result<(), Error> {
        let dir = self.dir();
        let dir_error = |error| Error::io(dir.display().to_string(), error);
        for sub in ["log", "state"] {
            fs::create_dir_all(dir.join(sub)).map_err(dir_error)?;
        }
        let short = if options.compositor.nested() {
            let short = tempfile::Builder::new()
                .prefix("ahy.")
                .rand_bytes(6)
                .tempdir_in("/tmp")
                .map_err(|error| Error::io("/tmp", error))?
                .keep();
            write(
                &dir.join("short-runtime"),
                &format!("{}\n", short.display()),
            )?;
            // the sockets' paths: <runtime>/hypr/<70-character signature>/.socket2.sock
            if !short_runtime_fits(&short) {
                return Err(Error::invalid(format!(
                    "start: {} is too long: the nested compositor's socket paths add 90 bytes, and a socket path is at most 107",
                    short.display()
                )));
            }
            std::os::unix::fs::symlink(&short, dir.join("runtime"))
                .map_err(|error| Error::io(dir.join("runtime").display().to_string(), error))?;
            Some(short)
        } else {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dir.join("runtime"))
                .map_err(|error| Error::io(dir.join("runtime").display().to_string(), error))?;
            None
        };
        // where the shell looks for keyboards (`ATRIA_TEST_KEYBOARDS`): none
        fs::create_dir(dir.join("runtime").join("keyboards"))
            .map_err(|error| Error::io(dir.join("runtime").display().to_string(), error))?;

        // our own, not /etc/dbus-1/session.conf, which a build sandbox lacks; no service files
        // either: activation would start the system's dconf, gvfs, or portals, which write to the
        // real home
        write(
            &dir.join("session-bus.conf"),
            &render(SESSION_BUS, dir, 1.0),
        )?;
        // no service files: nothing on this bus starts by activation, so system services are
        // absent until a test fakes them
        write(&dir.join("system-bus.conf"), &render(SYSTEM_BUS, dir, 1.0))?;
        // no hardware and no session manager: nothing here opens a device, and the defaults are fixed
        write(&dir.join("pipewire.conf"), PIPEWIRE)?;
        write(&dir.join("sway.conf"), &render(SWAY, dir, options.scale))?;

        let hyprctl_dir = plan
            .nested
            .as_deref()
            .and_then(Path::parent)
            .filter(|_| options.compositor == Compositor::Hyprland)
            .map(Path::to_path_buf);
        let startup = Startup {
            options,
            plan,
            // services the buses start inherit this environment: nothing in it may lead to the
            // live session
            env: self.services_env(options.compositor, short.as_deref(), hyprctl_dir.as_deref()),
        };
        startup.cancelled()?;
        for config in ["session-bus.conf", "system-bus.conf"] {
            let mut command = Command::new("dbus-daemon");
            command
                .arg(format!("--config-file={}", dir.join(config).display()))
                .args(["--fork", "--nopidfile"])
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            startup.env.apply(&mut command);
            let status = command
                .status()
                .map_err(|error| crate::procs::missing_or_io("dbus-daemon", error))?;
            if !status.success() {
                return Err(Error::invalid(format!(
                    "start: dbus-daemon failed: {status}"
                )));
            }
        }
        // by absolute path, so no drop-ins from /etc or the home directory apply: they may name
        // real devices
        let pipewire_log = dir.join("log/pipewire.log");
        let mut command = Command::new("pipewire");
        command.arg("-c").arg(dir.join("pipewire.conf"));
        startup.env.apply(&mut command);
        let pipewire = background(&mut command, &pipewire_log)?;
        write(&dir.join("pipewire.pid"), &format!("{}\n", pipewire.pid))?;
        startup.cancelled()?;

        options.compositor.start(self, &startup)?;

        let socket = dir.join("runtime/pipewire-0");
        startup.wait(
            TICKS,
            || is_socket(&socket),
            || !pipewire.exited(),
            || Error::Exited {
                what: "pipewire".into(),
                log: pipewire_log.clone(),
                output: String::new(),
            },
            || Error::TimedOut {
                message: "pipewire did not come up within 10 s".into(),
                log: pipewire_log.clone(),
            },
        )
    }

    /// Ends everything the session started: the clients first (a shell that is still running when
    /// its compositor, bus or audio server ends logs the loss as an error), then the rest, each
    /// by PID: SIGTERM, 5 s, SIGKILL. Keeps the logs and the end-to-end artefacts. Works on a
    /// session whose directory is gone.
    pub fn stop(&self) -> Result<(), Error> {
        terminate(|| self.procs.clients(self.dir()));
        terminate(|| self.pids());
        // a killed process takes a moment to leave the table
        for _ in 0..30 {
            if self.pids().is_empty() {
                break;
            }
            nap(TICK);
        }
        let left = self.pids();
        if !left.is_empty() {
            return Err(Error::NotStopped { pids: left });
        }
        let dir = self.dir();
        remove_short_runtime(dir);
        for name in RUNNING_ONLY {
            remove_any(&dir.join(name));
        }
        // each e2e shell's config, data, state and cache (icon and font caches) is bulky and read
        // by nobody
        if let Ok(runs) = fs::read_dir(dir.join("e2e")) {
            for run in runs.flatten() {
                for sub in ["config", "data", "state", "cache"] {
                    remove_any(&run.path().join(sub));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_runtime_directory_is_slash_tmp_ahy_and_six_characters() {
        assert!(is_short_runtime(Path::new("/tmp/ahy.a1B2c3")));
        assert!(!is_short_runtime(Path::new("/tmp/ahy.a1B2c")));
        assert!(!is_short_runtime(Path::new("/tmp/ahy.a1B2c3d")));
        assert!(!is_short_runtime(Path::new("/tmp/ahy.a/B2c3")));
        assert!(!is_short_runtime(Path::new("/home/x/tmp/ahy.a1B2c3")));
        assert!(!is_short_runtime(Path::new("/tmp")));
        assert!(!is_short_runtime(Path::new("/tmp/ahy.")));
    }

    #[test]
    fn hyprlands_socket_paths_need_a_runtime_path_of_17_bytes_or_less() {
        assert!(short_runtime_fits(Path::new("/tmp/ahy.a1B2c3")));
        assert!(short_runtime_fits(Path::new("12345678901234567")));
        assert!(!short_runtime_fits(Path::new("123456789012345678")));
        assert!(!short_runtime_fits(Path::new("/run/user/1000/ahy.a1B2c3")));
    }

    #[test]
    fn the_scale_and_the_directory_fill_the_templates() {
        let sway = render(SWAY, Path::new("/r/s"), 1.5);
        assert!(sway.contains("output * resolution 1920x1080 scale 1.5\n"));
        assert!(sway.contains("env >/r/s/sway.env.tmp && mv /r/s/sway.env.tmp /r/s/sway.env"));
        assert!(!sway.contains('@'));
        let bus = render(SESSION_BUS, Path::new("/r/s"), 1.0);
        assert!(bus.contains("<listen>unix:path=/r/s/runtime/bus</listen>"));
        let system = render(SYSTEM_BUS, Path::new("/r/s"), 1.0);
        assert!(system.contains("<listen>unix:path=/r/s/system-bus</listen>"));
        let kdl = render(NIRI_KDL, Path::new("/r/s"), 2.0);
        assert!(kdl.contains("scale 2\n"));
        assert!(!kdl.contains('@'));
        let lua = render(HYPRLAND_LUA, Path::new("/r/s"), 2.0);
        assert!(lua.contains(r#"scale = "2" })"#));
        assert!(!lua.contains("@SCALE@"));
        assert_eq!(render("scale @SCALE@", Path::new("/"), 1.0), "scale 1");
    }

    #[test]
    fn the_options_are_checked_before_anything_starts() {
        let bad = |options: StartOptions| Plan::resolve(&options).is_err();
        assert!(bad(StartOptions {
            scale: 0.0,
            ..StartOptions::default()
        }));
        assert!(bad(StartOptions {
            scale: f64::NAN,
            ..StartOptions::default()
        }));
        assert!(bad(StartOptions {
            outputs: 0,
            ..StartOptions::default()
        }));
        assert!(bad(StartOptions {
            gpu: Some(Gpu::Node(PathBuf::from("/nonexistent/renderD128"))),
            ..StartOptions::default()
        }));
        assert!(!bad(StartOptions::default()));
    }

    #[test]
    fn a_card_is_not_a_render_node() {
        assert!(!is_render_node(Path::new("/dev/dri/card0")));
        assert!(!is_render_node(Path::new("/dev/null")));
        assert!(!is_render_node(Path::new("/tmp/renderD128")));
    }

    #[test]
    fn the_sandbox_and_the_stack_are_what_the_checks_name() {
        // the sandbox refuses to go on when the seat is in reach, and says which check failed
        for check in [
            "sandbox: /dev/dri has",
            "sandbox: input or tty visible",
            "sandbox: a seat service visible",
            "sandbox: udev visible",
        ] {
            assert!(SANDBOX.contains(check), "{check}");
        }
        assert!(SANDBOX.contains("exec unshare --user --map-user=\"$OUTER_UID\""));
        assert!(HYPRLAND_STACK.contains("echo \"$signature\" >\"$SESSION/hypr.sig\""));
        assert!(NIRI_STACK.contains("echo \"$socket\" >\"$SESSION/niri.sock\""));
    }

    #[test]
    fn stop_removes_what_a_running_session_needs_and_keeps_the_logs() {
        let root = tempfile::tempdir().expect("tempdir");
        let proc = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t")
            .expect("session")
            .with_proc_root(proc.path());
        let dir = session.dir().to_path_buf();
        for sub in [
            "log",
            "runtime",
            "state",
            "e2e/run1/config",
            "e2e/run1/shots",
        ] {
            fs::create_dir_all(dir.join(sub)).expect("mkdir");
        }
        fs::write(dir.join("env"), "SWAYSOCK=/x\n").expect("env");
        fs::write(dir.join("sway.pid"), "1\n").expect("pid");
        fs::write(dir.join("log/sway.log"), "log").expect("log");
        fs::write(dir.join("e2e/run1/shots/a.png"), "png").expect("png");
        session.stop().expect("stop");
        for gone in ["runtime", "env", "sway.pid", "state", "e2e/run1/config"] {
            assert!(!dir.join(gone).exists(), "{gone}");
        }
        for kept in ["log/sway.log", "e2e/run1/shots/a.png"] {
            assert!(dir.join(kept).exists(), "{kept}");
        }
        // a session with no directory at all stops too
        let missing = Session::new(root.path(), "none")
            .expect("session")
            .with_proc_root(proc.path());
        assert!(missing.stop().is_ok());
    }
}
