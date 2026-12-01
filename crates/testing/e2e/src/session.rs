//! The headless session a test process runs in, for tests that need it without starting a shell: a
//! service against the session's sway, its buses or its PipeWire, or `gpg` answered through a
//! dialog.
//!
//! A test may assume the session as `start` made it: one output at the default scale, workspace 1
//! shown and focused. `Session::require()` notes the workspace each output shows and the focused
//! output, and puts them back when the test ends, a failed one included. The outputs themselves
//! are `keep_outputs`' job, which every test that plugs, unplugs, scales or powers an output takes.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::place;
use crate::shell::{Keyboard, Log, Pointer, drop_devices};
use crate::{retry, timeout};

/// One test at a time in a process owns the session: two would share the IPC socket, the keyboard
/// focus and the compositor's state.
static ONE: Mutex<()> = Mutex::new(());

thread_local! {
    static HELD: Cell<u32> = const { Cell::new(0) };
    // the action log of the outermost hold, which a nested one shares: a failed test's artefacts
    // list what it did through the session and through the shell in one sequence
    static LOG: RefCell<Option<Arc<Log>>> = const { RefCell::new(None) };
}

/// The right to use the session, held by a [`Session`] or a [`Shell`](crate::Shell). A thread that
/// holds it takes it again without waiting, so a test can have both.
#[derive(Debug)]
pub(crate) struct Hold {
    guard: Option<MutexGuard<'static, ()>>,
    log: Arc<Log>,
    /// What each output showed when the outermost hold began; `None` for a nested one.
    workspaces: Option<Shown>,
}

pub(crate) fn hold() -> Hold {
    let nested = HELD.get() > 0;
    // a failed test must not fail the ones after it
    let guard = (!nested).then(|| ONE.lock().unwrap_or_else(PoisonError::into_inner));
    HELD.update(|n| n + 1);
    let log =
        LOG.with_borrow_mut(|slot| Arc::clone(slot.get_or_insert_with(|| Arc::new(Log::new()))));
    Hold {
        guard,
        log,
        workspaces: None,
    }
}

impl Hold {
    /// Takes note of the workspaces the outputs show, to put them back when the test ends. Called
    /// once the session is known to be a headless one.
    fn note_workspaces(&mut self) {
        if self.guard.is_some() {
            self.workspaces = Shown::now().ok();
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        HELD.update(|n| n - 1);
        if HELD.get() == 0 {
            drop(LOG.take());
        }
        if let Some(workspaces) = &self.workspaces {
            restore_workspaces(workspaces);
        }
    }
}

/// The workspace each output shows, as `(workspace, output)`, and the output that has the focus.
#[derive(Debug)]
struct Shown {
    workspaces: Vec<(String, String)>,
    focused: Option<String>,
}

impl Shown {
    fn now() -> Result<Self, String> {
        Ok(Self {
            workspaces: place::visible_workspaces()?,
            focused: place::outputs()?
                .into_iter()
                .find(|output| output.focused)
                .map(|output| output.name),
        })
    }
}

/// Shows on each output the workspace it showed at the start of the test. Sway keeps a workspace
/// on the output it was made on, drops an empty one once it isn't shown, and moves one to another
/// output when its own goes, so a test that focused a second output or switched workspaces would
/// otherwise leave the next one with workspace 2 where it expects workspace 1. It never panics: a
/// failure is said on stderr, since a panic during an unwind aborts the test binary.
fn restore_workspaces(before: &Shown) {
    let now = match Shown::now() {
        Ok(now) => now,
        Err(error) => {
            eprintln!("the workspaces were not put back: {error}");
            return;
        }
    };
    match compositor() {
        Compositor::Hyprland => {
            restore_hyprland_workspaces(before, &now);
            return;
        }
        Compositor::Niri => {
            restore_niri_workspaces(before, &now);
            return;
        }
        Compositor::Sway => {}
    }
    let put = |args: &[&str]| {
        let socket = PathBuf::from(record(&session_dir(), "SWAYSOCK"));
        let done = Command::new("swaymsg")
            .args(["-q", "-s"])
            .arg(socket)
            .args(args)
            .stdout(Stdio::null())
            .status();
        if !done.is_ok_and(|status| status.success()) {
            eprintln!("the workspaces were not put back: swaymsg {args:?} failed");
        }
    };
    let mut moved = false;
    for (workspace, output) in &before.workspaces {
        if !now
            .workspaces
            .contains(&(workspace.clone(), output.clone()))
        {
            moved = true;
            put(&["focus", "output", output]);
            put(&["workspace", workspace]);
            put(&["move", "workspace", "to", "output", output]);
        }
    }
    if let Some(focused) = &before.focused
        && (moved || now.focused.as_ref() != Some(focused))
    {
        put(&["focus", "output", focused]);
    }
}

/// Shows on each monitor the workspace it showed at the start of the test, as Hyprland names it.
fn restore_hyprland_workspaces(before: &Shown, now: &Shown) {
    let put = |dispatcher: String| {
        if let Err(error) = hyprctl(&["dispatch", &dispatcher]) {
            eprintln!("the workspaces were not put back: {error}");
        }
    };
    for (workspace, output) in &before.workspaces {
        if !now
            .workspaces
            .contains(&(workspace.clone(), output.clone()))
        {
            put(format!("hl.dsp.focus({{ monitor = '{output}' }})"));
            put(format!("hl.dsp.focus({{ workspace = '{workspace}' }})"));
        }
    }
    if let Some(focused) = &before.focused
        && now.focused.as_ref() != Some(focused)
    {
        put(format!("hl.dsp.focus({{ monitor = '{focused}' }})"));
    }
}

/// Shows on niri's output the workspace it showed at the start of the test. niri drops an empty
/// workspace once it isn't shown, so a workspace is its index.
fn restore_niri_workspaces(before: &Shown, now: &Shown) {
    for (workspace, output) in &before.workspaces {
        if !now
            .workspaces
            .contains(&(workspace.clone(), output.clone()))
            && let Err(error) = niri_msg(&["action", "focus-workspace", workspace])
        {
            eprintln!("the workspaces were not put back: {error}");
        }
    }
}

/// The compositor the session runs, which decides how the kit asks it for outputs, windows and
/// workspaces and how it binds a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compositor {
    /// A headless sway (`headless start`).
    Sway,
    /// A Hyprland nested in a sandboxed labwc (`headless start --hyprland`).
    Hyprland,
    /// A niri nested in a sandboxed labwc (`headless start --niri`).
    Niri,
}

/// The session's compositor, from the session's own record of it.
pub(crate) fn compositor() -> Compositor {
    let dir = session_dir();
    if record_of(&dir, "HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        Compositor::Hyprland
    } else if record_of(&dir, "NIRI_SOCKET").is_some() {
        Compositor::Niri
    } else {
        Compositor::Sway
    }
}

/// Runs the session's `hyprctl` with `args` and returns what it prints. The signature and the
/// program come from the session's own record, never from the environment, and the runtime dir is
/// the one the session's `runtime` link leads to (the link's own path is too long for Hyprland's
/// sockets).
pub(crate) fn hyprctl(args: &[&str]) -> Result<String, String> {
    let dir = session_dir();
    let (Some(signature), Some(program)) = (
        record_of(&dir, "HYPRLAND_INSTANCE_SIGNATURE"),
        record_of(&dir, "ATRIA_TEST_HYPRCTL"),
    ) else {
        return Err("this session does not run Hyprland (headless start --hyprland)".to_owned());
    };
    let runtime = fs::canonicalize(dir.join("runtime"))
        .map_err(|error| format!("the session's runtime dir: {error}"))?;
    if !runtime.to_string_lossy().starts_with("/tmp/ahy.") {
        return Err(format!(
            "{} is not a Hyprland session's runtime dir",
            runtime.display()
        ));
    }
    let answer = Command::new(program)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("HYPRLAND_INSTANCE_SIGNATURE", signature)
        .args(args)
        .output()
        .map_err(|error| format!("running hyprctl: {error}"))?;
    let said = String::from_utf8_lossy(&answer.stdout).into_owned();
    // hyprctl exits 0 whatever Hyprland answers; a dispatcher or an eval that failed says so
    if answer.status.success() && !said.trim_start().starts_with("error") {
        Ok(said)
    } else {
        Err(format!(
            "hyprctl {args:?}: {} {said}{}",
            answer.status,
            String::from_utf8_lossy(&answer.stderr)
        ))
    }
}

/// What `hyprctl -j ARGS` prints, parsed.
pub(crate) fn hyprctl_json(args: &[&str]) -> Result<serde_json::Value, String> {
    let mut all = vec!["-j"];
    all.extend_from_slice(args);
    let said = hyprctl(&all)?;
    serde_json::from_str(&said).map_err(|error| format!("hyprctl {args:?}: {error}"))
}

/// Runs the session's `niri msg ARGS` and returns what it prints. The socket and the program come
/// from the session's own record, never from the environment.
pub(crate) fn niri_msg(args: &[&str]) -> Result<String, String> {
    let dir = session_dir();
    let (Some(socket), Some(program)) = (
        record_of(&dir, "NIRI_SOCKET"),
        record_of(&dir, "ATRIA_TEST_NIRI"),
    ) else {
        return Err("this session does not run niri (headless start --niri)".to_owned());
    };
    if !socket.starts_with("/tmp/ahy.") {
        return Err(format!("{socket} is not a niri session's socket"));
    }
    let answer = Command::new(program)
        .env("NIRI_SOCKET", socket)
        .arg("msg")
        .args(args)
        .output()
        .map_err(|error| format!("running niri: {error}"))?;
    if answer.status.success() {
        Ok(String::from_utf8_lossy(&answer.stdout).into_owned())
    } else {
        Err(format!(
            "niri msg {args:?}: {} {}",
            answer.status,
            String::from_utf8_lossy(&answer.stderr)
        ))
    }
}

/// What `niri msg --json ARGS` prints, parsed.
pub(crate) fn niri_json(args: &[&str]) -> Result<serde_json::Value, String> {
    let mut all = vec!["--json"];
    all.extend_from_slice(args);
    let said = niri_msg(&all)?;
    serde_json::from_str(&said).map_err(|error| format!("niri msg {args:?}: {error}"))
}

/// The headless session this process runs in, held until it drops: no other test of the process
/// starts a shell or types meanwhile, and the virtual devices go when it ends.
#[derive(Debug)]
#[must_use = "the session is held while this lives"]
pub struct Session {
    dir: PathBuf,
    log: Arc<Log>,
    _hold: Hold,
}

impl Session {
    /// Takes the session, waiting for a test of this process that holds it.
    ///
    /// Fails the test outside a headless session, or when `WAYLAND_DISPLAY` is not a display of it:
    /// what the kit starts and types into must never reach the user's desktop.
    ///
    /// It is the session a test runs in, without a shell: `open_window(title)` and
    /// `open_window_as(app_id, title)` map a small `xdg_toplevel` client of the kit (closed when
    /// dropped); `open_overlay(namespace)` and `open_greedy_overlay` map an overlay layer surface
    /// with exclusive keyboard interactivity; `open_text_field` and `hold_input_method` are a
    /// text-input client and a second input method; `own_selection` owns the clipboard;
    /// `bind(keys, command)` binds a key until the guard drops (on Hyprland `command` is
    /// `nop TEXT`, the `event` dispatcher); `focused_window()`, `output_rect()`,
    /// `create_output()`, `unplug_output(name)`, `output_scale()`, `pixel(output, x, y)`,
    /// `session_property`, `system_property`, `sink_volume()`, `set_sink_volume`, `streams()`
    /// (PipeWire streams a test makes) and `logind_actions()`.
    pub fn require() -> Self {
        crate::watch::install();
        let mut hold = hold();
        let dir = session_dir();
        crate::fakes::reset_for_this_thread(&dir);
        hold.note_workspaces();
        Self {
            dir,
            log: Arc::clone(&hold.log),
            _hold: hold,
        }
    }

    /// The action log the test's artefacts list.
    pub(crate) fn log(&self) -> Arc<Log> {
        Arc::clone(&self.log)
    }

    /// The session's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The session's private runtime directory: its sockets, its PipeWire's among them.
    pub fn runtime_dir(&self) -> PathBuf {
        self.dir.join("runtime")
    }

    /// The session's sway socket, from the session's own record of it, never from `SWAYSOCK`.
    pub fn sway_socket(&self) -> PathBuf {
        let socket = PathBuf::from(self.record("SWAYSOCK"));
        assert!(
            socket.starts_with(&self.dir),
            "{} is outside the session",
            socket.display()
        );
        socket
    }

    /// The session's Wayland display socket, from the session's own record of it.
    pub fn display_socket(&self) -> PathBuf {
        self.runtime_dir().join(self.record("WAYLAND_DISPLAY"))
    }

    /// The address of the session's own session bus.
    pub fn session_bus(&self) -> String {
        bus(&self.runtime_dir().join("bus"))
    }

    /// The address of the session's own system bus.
    pub fn system_bus(&self) -> String {
        bus(&self.dir.join("system-bus"))
    }

    /// The names of the session's outputs, in sway's order.
    pub fn outputs(&self) -> Vec<String> {
        place::outputs()
            .unwrap_or_else(|error| panic!("{error}"))
            .into_iter()
            .map(|output| output.name)
            .collect()
    }

    /// A property of an object on the session's own session bus, as `dbus-send` prints it: the
    /// value without its type, and a string without its quotes.
    pub fn session_property(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        property: &str,
    ) -> String {
        property_of(&self.session_bus(), destination, path, interface, property)
    }

    /// As [`session_property`](Self::session_property), on the session's own system bus.
    pub fn system_property(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        property: &str,
    ) -> String {
        property_of(&self.system_bus(), destination, path, interface, property)
    }

    /// What makes streams and links in the session's own PipeWire, for the tests of what a session
    /// manager would have done (`Streams::stream` and `link`).
    pub fn streams(&self) -> crate::Streams {
        crate::Streams {
            socket: self.runtime_dir().join("pipewire-0"),
        }
    }

    /// The volume of the session's first sink on the cubic scale (the one people expect, see
    /// `atria-audio`), read from the session's own PipeWire.
    pub fn sink_volume(&self) -> f64 {
        let linear = self
            .first_sink()
            .pointer("/info/params/Props/0/channelVolumes/0")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or_else(|| panic!("a sink with channel volumes in pw-dump"));
        linear.cbrt()
    }

    /// Sets every channel of the session's first sink to `volume` on the cubic scale, in the
    /// session's own PipeWire. The sink keeps its volume for the session's life, so a test that
    /// moves it sets where it starts rather than relying on what ran before it.
    pub fn set_sink_volume(&self, volume: f64) {
        let sink = self.first_sink();
        let id = sink
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_else(|| panic!("the sink's id in pw-dump"));
        let channels = sink
            .pointer("/info/params/Props/0/channelVolumes")
            .and_then(serde_json::Value::as_array)
            .map_or(2, Vec::len);
        let linear = volume.powi(3).to_string();
        let volumes = vec![linear.as_str(); channels].join(", ");
        let status = Command::new("pw-cli")
            .env("XDG_RUNTIME_DIR", self.runtime_dir())
            .args(["set-param", &id.to_string(), "Props"])
            .arg(format!("{{ channelVolumes: [ {volumes} ] }}"))
            .stdout(Stdio::null())
            .status()
            .unwrap_or_else(|error| panic!("running pw-cli: {error}"));
        assert!(status.success(), "pw-cli set-param on sink {id}: {status}");
    }

    /// The session's first `Audio/Sink` node in `pw-dump`.
    fn first_sink(&self) -> serde_json::Value {
        let answer = Command::new("pw-dump")
            .env("XDG_RUNTIME_DIR", self.runtime_dir())
            .output()
            .unwrap_or_else(|error| panic!("running pw-dump: {error}"));
        let nodes: serde_json::Value = serde_json::from_slice(&answer.stdout)
            .unwrap_or_else(|error| panic!("pw-dump: {error}"));
        nodes
            .as_array()
            .into_iter()
            .flatten()
            .find(|node| {
                node.pointer("/info/props/media.class")
                    .and_then(serde_json::Value::as_str)
                    == Some("Audio/Sink")
            })
            .cloned()
            .unwrap_or_else(|| panic!("an Audio/Sink node in pw-dump"))
    }

    /// The power actions the fake logind was asked for since the session's fakes started, oldest
    /// first (`PowerOff`, `Reboot`, `Suspend`, `Hibernate`), from the fakes' log.
    pub fn logind_actions(&self) -> Vec<String> {
        let log =
            fs::read_to_string(self.dir.join("log/headless-fakes.log")).unwrap_or_else(|error| {
                panic!("the fakes' log (is `headless fakes` running?): {error}")
            });
        log.lines()
            .filter(|line| line.contains("logind: does nothing"))
            .filter_map(|line| {
                let (_, rest) = line.split_once("action=")?;
                rest.split_whitespace()
                    .next()
                    .map(|action| action.trim_matches('"').to_owned())
            })
            .collect()
    }

    /// The scale of the session's focused output.
    pub fn output_scale(&self) -> f64 {
        place::outputs()
            .unwrap_or_else(|error| panic!("{error}"))
            .into_iter()
            .find(|output| output.focused)
            .map_or_else(
                || panic!("a focused output with a scale"),
                |output| output.scale,
            )
    }

    /// Runs `swaymsg` against the session's sway; fails the test when it does.
    pub fn swaymsg(&self, args: &[&str]) {
        if let Err(error) = self.try_swaymsg(args) {
            panic!("{error}");
        }
    }

    /// [`swaymsg`](Self::swaymsg) that reports a failure instead of panicking, for a `Drop` that
    /// puts the session back: a panic there during an unwind aborts the whole test binary.
    ///
    /// # Errors
    /// The message when `swaymsg` can't run or exits with a failure.
    pub fn try_swaymsg(&self, args: &[&str]) -> Result<(), String> {
        if compositor() != Compositor::Sway {
            return Err(format!(
                "swaymsg {args:?}: this session runs another compositor, which this helper does not serve"
            ));
        }
        let _slow = self.log.act(format!("swaymsg {args:?}"));
        let status = Command::new("swaymsg")
            .args(["-q", "-s"])
            .arg(self.sway_socket())
            .args(args)
            .stdout(Stdio::null())
            .status()
            .map_err(|error| format!("running swaymsg: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("swaymsg {args:?}: {status}"))
        }
    }

    /// Which compositor the session runs.
    pub fn compositor(&self) -> Compositor {
        compositor()
    }

    /// Runs `hyprctl` against the session's Hyprland and returns what it prints; fails the test
    /// when it can't, or when Hyprland answers with an error (`hyprctl eval` and `dispatch` print
    /// `error: …` and exit 0).
    pub fn hyprctl(&self, args: &[&str]) -> String {
        let _slow = self.log.act(format!("hyprctl {args:?}"));
        hyprctl(args).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Runs `niri msg ARGS` against the session's niri and returns what it prints (`--json` goes
    /// in `args`); fails the test when it can't.
    pub fn niri(&self, args: &[&str]) -> String {
        let _slow = self.log.act(format!("niri msg {args:?}"));
        niri_msg(args).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Binds `keys` in the session's compositor to `command`; the binding goes when the returned
    /// guard drops, so the next test doesn't hear it.
    ///
    /// `command` is a sway command (`bindsym`). On Hyprland only `nop TEXT` is served, as the
    /// `event` dispatcher with TEXT (`compositors.md`), and `keys` are sway's (`Ctrl+Alt+F10`).
    /// niri binds nothing at run time: this fails the test there.
    pub fn bind(&self, keys: &str, command: &str) -> Binding<'_> {
        assert!(
            compositor() != Compositor::Niri,
            "niri binds keys from its config, not at run time"
        );
        if compositor() == Compositor::Hyprland {
            let Some(text) = command.strip_prefix("nop ") else {
                panic!("on Hyprland a binding is `nop TEXT`, not {command:?}");
            };
            let keys = hyprland_keys(keys);
            self.hyprctl(&[
                "eval",
                &format!("hl.bind({keys:?}, hl.dsp.event({text:?}))"),
            ]);
            return Binding {
                session: self,
                keys,
            };
        }
        self.swaymsg(&["bindsym", keys, command]);
        Binding {
            session: self,
            keys: keys.to_owned(),
        }
    }

    /// The window of the compositor's with this app id, as sway's tree lists it: whether it floats,
    /// has the focus, and where its content is. `None` while none is mapped.
    pub fn sway_window(&self, app_id: &str) -> Option<crate::SwayWindow> {
        place::sway_window(app_id).unwrap_or_else(|error| panic!("{error}"))
    }

    /// The focused output's rectangle in logical pixels, as `(x, y, width, height)`.
    pub fn output_rect(&self) -> (i32, i32, i32, i32) {
        place::focused_output_rect().unwrap_or_else(|error| panic!("{error}"))
    }

    /// The rectangle of the output `name` in logical pixels, as `(x, y, width, height)`.
    pub fn output_rect_of(&self, name: &str) -> (i32, i32, i32, i32) {
        place::output_rect_of(name).unwrap_or_else(|error| panic!("{error}"))
    }

    /// The title of the window the compositor has focused, if one is.
    pub fn focused_window(&self) -> Option<String> {
        if compositor() == Compositor::Hyprland {
            let window = hyprctl_json(&["activewindow"]).unwrap_or_else(|error| panic!("{error}"));
            return window.get("title")?.as_str().map(str::to_owned);
        }
        if compositor() == Compositor::Niri {
            let window = niri_json(&["focused-window"]).unwrap_or_else(|error| panic!("{error}"));
            return window.get("title")?.as_str().map(str::to_owned);
        }
        let tree = sway_json("get_tree").unwrap_or_else(|error| panic!("{error}"));
        focused_title(&tree)
    }

    /// The session's fake services: typed handles to what they were called, to fail or delay
    /// their answers, to take them off the bus and back, and to set their state. They start each
    /// test at the scenario's state (see [`Fakes`](crate::Fakes)).
    pub fn fakes(&self) -> crate::Fakes {
        crate::Fakes::at(&self.dir)
    }

    /// Whether the session's fake services run.
    pub fn fakes_run(&self) -> bool {
        running_fakes(&self.dir).is_some()
    }

    /// Ends the session's fake services (`headless fakes --stop`) for a test of how the shell
    /// behaves while the services it uses are not there. When the returned guard drops, the
    /// session has its fakes as it had them: running again from the same program with the same
    /// scenario, or not at all if none ran. The guard's [`start`](WithoutFakes::start) starts them in the
    /// test, with that scenario or the default one. Finds `headless-fakes` on the `PATH`, as
    /// `headless run` has it, when it did not run before.
    pub fn without_fakes(&self) -> WithoutFakes {
        let Some(headless) = atria_headless::Session::current() else {
            panic!("{} is not a headless session directory", self.dir.display());
        };
        let before = running_fakes(&self.dir);
        let guard = WithoutFakes {
            session: headless,
            ran: before.is_some(),
            before: before.unwrap_or_default(),
            running: false,
        };
        guard.session.stop_fakes();
        guard
    }

    /// Opens a small window of the test's own titled `title`, which sway maps and tiles; it closes
    /// when the returned [`Client`](crate::Client) is dropped.
    pub fn open_window(&self, title: &str) -> crate::Client {
        self.open_window_as("atria-e2e", title)
    }

    /// As [`open_window`](Self::open_window), for the application `app_id`.
    pub fn open_window_as(&self, app_id: &str, title: &str) -> crate::Client {
        let _slow = self.log.act(format!("open window {title:?} of {app_id:?}"));
        crate::Client::open(&self.display_socket(), app_id, title, None)
    }

    /// As [`open_window`](Self::open_window), with a text field that enables text input when the
    /// window gets the keyboard, so the compositor's relay activates an input method for it. What
    /// an input method writes is [`Client::written`](crate::Client::written).
    pub fn open_text_field(&self, title: &str, field: crate::TextField) -> crate::Client {
        let _slow = self.log.act(format!("open text field {title:?}"));
        crate::Client::open(&self.display_socket(), "atria-e2e", title, Some(field))
    }

    /// Takes the seat's input method for the test's own client, as fcitx5 would, until the returned
    /// value drops.
    pub fn hold_input_method(&self) -> crate::InputMethodHolder {
        let _slow = self.log.act("hold the input method");
        crate::InputMethodHolder::open(&self.display_socket())
    }

    /// Maps an overlay layer surface of the test's own that takes all keyboard input, which sway
    /// gives it when it maps; it goes when the returned [`Overlay`](crate::Overlay) is dropped.
    pub fn open_overlay(&self, namespace: &str) -> crate::Overlay {
        let _slow = self.log.act(format!("open overlay {namespace:?}"));
        crate::Overlay::open(&self.display_socket(), namespace, false)
    }

    /// The same, a surface that maps itself again whenever it loses the keyboard, as a client that
    /// grabs on every map does.
    pub fn open_greedy_overlay(&self, namespace: &str) -> crate::Overlay {
        let _slow = self.log.act(format!("open greedy overlay {namespace:?}"));
        crate::Overlay::open(&self.display_socket(), namespace, true)
    }

    /// Takes the clipboard selection with a client of the test's own that offers `types` and
    /// answers a request for the text as `serves` says; the selection is released when the
    /// returned [`SelectionOwner`](crate::SelectionOwner) is dropped.
    pub fn own_selection(
        &self,
        types: &[&str],
        text: &str,
        serves: crate::Serves,
    ) -> crate::SelectionOwner {
        let _slow = self
            .log
            .act(format!("own the selection with {types:?} ({serves:?})"));
        crate::SelectionOwner::take(&self.display_socket(), types, text, serves)
    }

    /// Opens a small floating window of the test's own at `(x, y)` of the output layout. A press of
    /// the left button in it starts a drag that offers `types`, each with `text` as its content
    /// served as `serves` says, and allows `actions`. The window closes when the returned
    /// [`DragSource`](crate::DragSource) is dropped.
    pub fn open_drag_source(
        &self,
        types: &[&str],
        text: &str,
        serves: crate::Serves,
        actions: crate::Actions,
        at: (i32, i32),
    ) -> crate::DragSource {
        let _slow = self
            .log
            .act(format!("open a drag source of {types:?} ({serves:?})"));
        let app_id = format!("atria-e2e-drag-{}", std::process::id());
        let source = crate::DragSource::open(
            &self.display_socket(),
            &app_id,
            types,
            text,
            serves,
            actions,
        );
        crate::eventually("the drag source's window to be mapped", || {
            self.sway_window(&app_id).is_some()
        });
        let criteria = format!("[app_id={app_id}]");
        self.swaymsg(&[
            &criteria,
            "floating",
            "enable,",
            "move",
            "absolute",
            "position",
            &at.0.to_string(),
            &at.1.to_string(),
        ]);
        source
    }

    /// Opens a small floating window of the test's own at `(x, y)` of the output layout that takes
    /// the drags over it as `mode` says. The window closes when the returned
    /// [`DropTarget`](crate::DropTarget) is dropped.
    pub fn open_drop_target(&self, mode: crate::DropMode, at: (i32, i32)) -> crate::DropTarget {
        let _slow = self.log.act(format!("open a drop target ({mode:?})"));
        let app_id = format!("atria-e2e-target-{}-{mode:?}", std::process::id());
        let target = crate::DropTarget::open(&self.display_socket(), &app_id, mode);
        crate::eventually("the drop target's window to be mapped", || {
            self.sway_window(&app_id).is_some()
        });
        let criteria = format!("[app_id={app_id}]");
        self.swaymsg(&[
            &criteria,
            "floating",
            "enable,",
            "move",
            "absolute",
            "position",
            &at.0.to_string(),
            &at.1.to_string(),
        ]);
        target
    }

    /// The session's virtual keyboard, made on first use and kept until the session ends.
    pub fn keyboard(&self) -> Keyboard<'_> {
        Keyboard::new(&self.log)
    }

    /// The session's virtual pointer, made on first use and kept until the session ends.
    pub fn pointer(&self) -> Pointer<'_> {
        Pointer::new(&self.log)
    }

    /// Plugs in a new output, as `swaymsg create_output` does, and waits for it; its name.
    ///
    /// Take [`keep_outputs`](Self::keep_outputs) first, so the output goes when the test ends.
    pub fn create_output(&self) -> String {
        assert!(
            compositor() != Compositor::Niri,
            "niri nested has one output"
        );
        let before = self.outputs();
        if compositor() == Compositor::Hyprland {
            self.hyprctl(&["output", "create", "headless"]);
        } else {
            self.swaymsg(&["create_output"]);
        }
        retry(timeout(), || {
            let now = place::outputs()?;
            now.into_iter()
                .map(|output| output.name)
                .find(|name| !before.contains(name))
                .ok_or_else(|| "no new output yet".to_owned())
        })
        .unwrap_or_else(|seen| panic!("create_output: {seen}"))
    }

    /// Unplugs the output `name`.
    pub fn unplug_output(&self, name: &str) {
        assert!(
            compositor() != Compositor::Niri,
            "niri nested has one output"
        );
        if compositor() == Compositor::Hyprland {
            self.hyprctl(&["output", "remove", name]);
        } else {
            self.swaymsg(&["output", name, "unplug"]);
        }
    }

    /// Stops the session's sway until the returned guard drops: nothing it draws, configures or
    /// answers moves meanwhile, so a window made now never draws. Wayland requests of the shell
    /// that wait for an answer wait for the guard too, so the shell is only asked what it answers
    /// by itself (IPC) while it is held.
    pub fn freeze_compositor(&self) -> CompositorFrozen {
        assert!(
            compositor() == Compositor::Sway,
            "freeze_compositor stops sway's process; Hyprland and niri run in a sandbox of their own"
        );
        let pid = fs::read_to_string(self.dir.join("sway.pid"))
            .unwrap_or_else(|error| panic!("the session's sway.pid: {error}"))
            .trim()
            .to_owned();
        assert!(
            pid.chars().all(|digit| digit.is_ascii_digit()) && !pid.is_empty(),
            "the session's sway.pid: {pid:?}"
        );
        self.log.record(format!("freeze the compositor {pid}"));
        signal(&pid, "-STOP");
        CompositorFrozen { pid }
    }

    /// Takes note of the session's outputs now, and puts them back when the returned guard drops:
    /// outputs that came since are unplugged, and the others get their scale, their power and the
    /// focus back. A test that plugs, unplugs, scales or powers outputs holds one, so the next
    /// test starts from the session it expects.
    ///
    /// An output the test unplugged can't come back under its name (sway names a new one after
    /// the count), so a test unplugs only outputs it made.
    pub fn keep_outputs(&self) -> OutputsKept<'_> {
        OutputsKept {
            session: self,
            kept: place::outputs().unwrap_or_else(|error| panic!("{error}")),
        }
    }

    /// The colour of one pixel of `output`'s own picture, `[red, green, blue]`, read through grim.
    ///
    /// `x` and `y` are physical pixels from the output's top left corner: a picture of an output
    /// at scale 1.5 has 1.5 pixels to a logical one. Waits for nothing: a test that wants the
    /// frame it just caused waits for the window's `last_frame_ns` first.
    pub fn pixel(&self, output: &str, x: u32, y: u32) -> [u8; 3] {
        self.log.record(format!("pixel {x},{y} of {output}"));
        let shot = Command::new("grim")
            .args(["-t", "ppm", "-o", output, "-"])
            .output()
            .unwrap_or_else(|error| panic!("running grim: {error}"));
        assert!(shot.status.success(), "grim failed: {}", shot.status);
        ppm_pixel(&shot.stdout, x, y).unwrap_or_else(|error| panic!("grim's picture: {error}"))
    }

    /// A value of the file `headless start` writes.
    fn record(&self, key: &str) -> String {
        record(&self.dir, key)
    }
}

fn record(dir: &Path, key: &str) -> String {
    record_of(dir, key).unwrap_or_else(|| panic!("{key} in the session's env file"))
}

/// A value of the session's env file, if it has one.
fn record_of(dir: &Path, key: &str) -> Option<String> {
    let record = fs::read_to_string(dir.join("env"))
        .unwrap_or_else(|error| panic!("the session's env file: {error}"));
    record
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .map(str::to_owned)
}

/// The answer of sway's `swaymsg -t KIND -r` in the session, which the socket from the session's
/// own record of it carries, never `SWAYSOCK`.
pub(crate) fn sway_json(kind: &str) -> Result<serde_json::Value, String> {
    let dir = session_dir();
    let socket = PathBuf::from(record(&dir, "SWAYSOCK"));
    if !socket.starts_with(&dir) {
        return Err(format!("{} is outside the session", socket.display()));
    }
    let answer = Command::new("swaymsg")
        .arg("-s")
        .arg(&socket)
        .args(["-t", kind, "-r"])
        .output()
        .map_err(|error| format!("running swaymsg: {error}"))?;
    serde_json::from_slice(&answer.stdout).map_err(|error| format!("swaymsg {kind}: {error}"))
}

/// Sway's `Ctrl+Alt+F10` as Hyprland binds it: `Ctrl + Alt + F10`.
fn hyprland_keys(keys: &str) -> String {
    keys.split('+').collect::<Vec<_>>().join(" + ")
}

/// A key binding of the session's compositor, removed when it drops.
#[derive(Debug)]
#[must_use = "the key is unbound when this drops"]
pub struct Binding<'a> {
    session: &'a Session,
    keys: String,
}

impl Drop for Binding<'_> {
    fn drop(&mut self) {
        // a failure to unbind must not panic during an unwind; the session's sway ends with the run
        let unbound = if compositor() == Compositor::Hyprland {
            hyprctl(&["eval", &format!("hl.unbind({:?})", self.keys)]).map(drop)
        } else if compositor() == Compositor::Niri {
            Ok(())
        } else {
            self.session.try_swaymsg(&["unbindsym", &self.keys])
        };
        if let Err(error) = unbound {
            eprintln!("{error}");
        }
    }
}

fn property_of(
    bus: &str,
    destination: &str,
    path: &str,
    interface: &str,
    property: &str,
) -> String {
    let answer = Command::new("dbus-send")
        .arg(format!("--bus={bus}"))
        .args(["--print-reply", &format!("--dest={destination}"), path])
        .arg("org.freedesktop.DBus.Properties.Get")
        .args([format!("string:{interface}"), format!("string:{property}")])
        .output()
        .unwrap_or_else(|error| panic!("running dbus-send: {error}"));
    assert!(
        answer.status.success(),
        "dbus-send {destination} {property}: {}",
        String::from_utf8_lossy(&answer.stderr)
    );
    let text = String::from_utf8_lossy(&answer.stdout);
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("variant"))
        .unwrap_or_else(|| panic!("a variant in dbus-send's answer: {text}"));
    let (_, value) = value.trim().split_once(' ').unwrap_or(("", value));
    value.trim().trim_matches('"').to_owned()
}

/// The name of the focused leaf of sway's tree.
fn focused_title(node: &serde_json::Value) -> Option<String> {
    if node.get("focused").and_then(serde_json::Value::as_bool) == Some(true)
        && node.get("pid").is_some()
    {
        return node.get("name")?.as_str().map(str::to_owned);
    }
    ["nodes", "floating_nodes"]
        .into_iter()
        .filter_map(|key| node.get(key)?.as_array())
        .flatten()
        .find_map(focused_title)
}

/// The session with its fake services stopped by [`Session::without_fakes`]; the session has its
/// fakes as before when it drops, so a failed test leaves the next one what it found.
#[derive(Debug)]
#[must_use = "the fakes are put back when this drops"]
pub struct WithoutFakes {
    session: atria_headless::Session,
    /// Whether the fakes ran before, and how.
    ran: bool,
    before: RunningFakes,
    running: bool,
}

impl WithoutFakes {
    /// Starts the fake services, with the scenario they ran with before or the default one, and
    /// waits until they own their names.
    pub fn start(&mut self) {
        self.start_fakes()
            .unwrap_or_else(|error| panic!("starting the fakes: {error}"));
        self.running = true;
    }

    fn start_fakes(&self) -> Result<(), atria_headless::Error> {
        // the one on the `PATH` may be older than the one that ran
        let scenario = self.before.arguments.first().map(Path::new);
        self.session
            .fakes(scenario, self.before.program.as_deref())
            .map(drop)
    }
}

impl Drop for WithoutFakes {
    fn drop(&mut self) {
        if self.running != self.ran {
            if self.ran {
                // best effort: a failing test is what gets reported
                drop(self.start_fakes());
            } else {
                self.session.stop_fakes();
            }
        }
    }
}

/// How the session's fake services run.
#[derive(Debug, Default)]
struct RunningFakes {
    /// The binary, unless it was replaced since it started.
    program: Option<PathBuf>,
    /// Its arguments: the scenario.
    arguments: Vec<String>,
}

/// How the session's fake services run, `None` when they do not: the process named
/// `headless-fakes` that carries the session's marker.
fn running_fakes(dir: &Path) -> Option<RunningFakes> {
    let marker = format!("ATRIA_TEST_HEADLESS={}", dir.display());
    fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let comm = fs::read_to_string(path.join("comm")).ok()?;
        if comm.trim() != "headless-fakes" {
            return None;
        }
        let environ = fs::read(path.join("environ")).ok()?;
        if !environ
            .split(|&byte| byte == 0)
            .any(|var| var == marker.as_bytes())
        {
            return None;
        }
        let cmdline = fs::read(path.join("cmdline")).ok()?;
        Some(RunningFakes {
            // a rebuilt binary reads as `<path> (deleted)`, which is no file
            program: fs::read_link(path.join("exe"))
                .ok()
                .filter(|program| program.is_file()),
            arguments: cmdline
                .split(|&byte| byte == 0)
                .skip(1)
                .filter(|word| !word.is_empty())
                .map(|word| String::from_utf8_lossy(word).into_owned())
                .collect(),
        })
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        drop_devices();
    }
}

fn signal(pid: &str, signal: &str) {
    let sent = Command::new("kill").args([signal, pid]).status();
    assert!(
        sent.is_ok_and(|status| status.success()),
        "kill {signal} {pid}"
    );
}

/// The session's sway, stopped; it goes on when this drops, a failing test's unwind included.
#[derive(Debug)]
#[must_use = "the compositor goes on when this drops"]
pub struct CompositorFrozen {
    pid: String,
}

impl Drop for CompositorFrozen {
    fn drop(&mut self) {
        // best effort: a failing test is what gets reported
        drop(Command::new("kill").args(["-CONT", &self.pid]).status());
    }
}

/// Puts the session's outputs back as they were when [`Session::keep_outputs`] took note of them,
/// whatever the test did. It never panics: a failure is said on stderr, since a panic during an
/// unwind aborts the whole test binary.
#[derive(Debug)]
#[must_use = "the outputs are put back when this drops"]
pub struct OutputsKept<'a> {
    session: &'a Session,
    kept: Vec<place::Output>,
}

impl Drop for OutputsKept<'_> {
    fn drop(&mut self) {
        // a disabled output has no scale and isn't in `place::outputs`, but it is still plugged in
        let now = match place::all_output_names() {
            Ok(now) => now,
            Err(error) => {
                eprintln!("the outputs were not put back: {error}");
                return;
            }
        };
        if compositor() == Compositor::Niri {
            // niri nested has one output, which the kit doesn't change
            return;
        }
        if compositor() == Compositor::Hyprland {
            // what a test plugs in goes; Hyprland's scale and power are not changed by the kit
            for name in now
                .iter()
                .filter(|name| !self.kept.iter().any(|kept| &kept.name == *name))
            {
                if let Err(error) = hyprctl(&["output", "remove", name]) {
                    eprintln!("the outputs were not put back: {error}");
                }
            }
            return;
        }
        let put = |args: &[&str]| {
            if let Err(error) = self.session.try_swaymsg(args) {
                eprintln!("the outputs were not put back: {error}");
            }
        };
        for name in &now {
            if !self.kept.iter().any(|kept| &kept.name == name) {
                put(&["output", name, "unplug"]);
            }
        }
        for kept in &self.kept {
            put(&["output", &kept.name, "scale", &kept.scale.to_string()]);
            put(&[
                "output",
                &kept.name,
                "power",
                if kept.powered { "on" } else { "off" },
            ]);
        }
        if let Some(focused) = self.kept.iter().find(|kept| kept.focused) {
            put(&["focus", "output", &focused.name]);
        }
    }
}

/// One pixel of a binary PPM (`P6`) picture.
fn ppm_pixel(ppm: &[u8], x: u32, y: u32) -> Result<[u8; 3], String> {
    // "P6", width, height and the maximum value, separated by white space, then one white space
    let mut at = 0;
    let mut field = || -> Result<&[u8], String> {
        while ppm.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let start = at;
        while ppm.get(at).is_some_and(|byte| !byte.is_ascii_whitespace()) {
            at += 1;
        }
        ppm.get(start..at)
            .filter(|field| !field.is_empty())
            .ok_or_else(|| "the header ends early".to_owned())
    };
    let number = |field: &[u8]| {
        std::str::from_utf8(field)
            .ok()
            .and_then(|text| text.parse::<usize>().ok())
            .ok_or_else(|| "the header has a bad number".to_owned())
    };
    if field()? != b"P6" {
        return Err("not a P6 picture".to_owned());
    }
    let (width, height) = (number(field()?)?, number(field()?)?);
    if number(field()?)? != 255 {
        return Err("not 8 bits a channel".to_owned());
    }
    let pixels = ppm.get(at + 1..).unwrap_or_default();
    let (x, y) = (x as usize, y as usize);
    if x >= width || y >= height {
        return Err(format!("{x},{y} is outside the {width}x{height} picture"));
    }
    let start = (y * width + x) * 3;
    match pixels.get(start..start + 3) {
        Some(&[red, green, blue]) => Ok([red, green, blue]),
        _ => Err("the picture ends early".to_owned()),
    }
}

fn bus(socket: &Path) -> String {
    assert!(socket.exists(), "no bus at {}", socket.display());
    format!("unix:path={}", socket.display())
}

/// The session's directory, if this process runs inside a headless session whose display it uses.
pub(crate) fn session_dir() -> PathBuf {
    atria_headless_input::session_dir().unwrap_or_else(|error| match error {
        atria_headless_input::Error::NotInSession => panic!(
            "end-to-end tests run inside a headless session: headless -n NAME run cargo test … -- --ignored"
        ),
        other => panic!("{other}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nested_hold_shares_the_log_of_the_outer_one() {
        let outer = hold();
        let inner = hold();
        assert!(Arc::ptr_eq(&outer.log, &inner.log));
        let first = Arc::clone(&outer.log);
        drop(inner);
        drop(outer);
        assert!(!Arc::ptr_eq(&first, &hold().log));
    }

    #[test]
    fn a_ppm_pixel_is_read_by_row_and_column() {
        let mut ppm = b"P6\n3 2\n255\n".to_vec();
        // three pixels a row, two rows
        ppm.extend(0..18_u8);
        assert_eq!(ppm_pixel(&ppm, 0, 0).unwrap(), [0, 1, 2]);
        assert_eq!(ppm_pixel(&ppm, 2, 0).unwrap(), [6, 7, 8]);
        assert_eq!(ppm_pixel(&ppm, 0, 1).unwrap(), [9, 10, 11]);
        assert_eq!(ppm_pixel(&ppm, 2, 1).unwrap(), [15, 16, 17]);
        // outside, a short picture, a different format
        assert!(ppm_pixel(&ppm, 3, 0).is_err());
        assert!(ppm_pixel(&ppm, 0, 2).is_err());
        assert!(ppm_pixel(&ppm[..20], 2, 1).is_err());
        assert!(ppm_pixel(b"P5\n1 1\n255\n\0", 0, 0).is_err());
        assert!(ppm_pixel(b"P6\n1", 0, 0).is_err());
    }
}
