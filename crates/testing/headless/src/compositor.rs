//! The compositors a session can run: how each is addressed, and what it says about itself.

use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::procs::signal;
use crate::session::Session;

/// How long a compositor's IPC may take: a hung compositor must not hang the caller.
const IPC: Duration = Duration::from_secs(5);

/// A compositor kind. Another one is one more variant: its start (`lifecycle.rs`), its readiness
/// and IPC (here) and its environment (`desktop`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compositor {
    /// sway with the headless backend, started directly.
    #[default]
    Sway,
    /// Hyprland, nested in a headless labwc inside a sandbox with no seat.
    Hyprland,
    /// niri, nested in a headless labwc inside the same sandbox.
    Niri,
}

impl Compositor {
    /// What `XDG_CURRENT_DESKTOP` says in the session.
    pub fn desktop(self) -> &'static str {
        match self {
            Self::Sway => "sway",
            Self::Hyprland => "Hyprland",
            Self::Niri => "niri",
        }
    }

    /// Whether the compositor runs nested in labwc inside the sandbox, in a short runtime directory.
    pub(crate) fn nested(self) -> bool {
        matches!(self, Self::Hyprland | Self::Niri)
    }

    /// Whether the compositor of `session` answers its IPC.
    pub(crate) fn answers(self, session: &Session) -> bool {
        let args: &[&str] = match self {
            Self::Sway => &["-t", "get_version"],
            Self::Hyprland => &["version"],
            Self::Niri => &["msg", "--json", "version"],
        };
        session
            .ipc(self, args)
            .is_some_and(|output| output.status.success())
    }

    /// Whether the seat has a keyboard.
    pub(crate) fn seat_has_keyboard(self, session: &Session) -> bool {
        let args: &[&str] = match self {
            Self::Sway => &["-t", "get_inputs"],
            Self::Hyprland => &["devices", "-j"],
            Self::Niri => &["msg", "--json", "keyboard-layouts"],
        };
        let Some(output) = session.ipc(self, args).filter(|o| o.status.success()) else {
            return false;
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            return false;
        };
        match self {
            Self::Sway => json.as_array().is_some_and(|inputs| {
                inputs.iter().any(|input| {
                    input.get("type").and_then(|kind| kind.as_str()) == Some("keyboard")
                })
            }),
            Self::Hyprland => json
                .get("keyboards")
                .and_then(|keyboards| keyboards.as_array())
                .is_some_and(|keyboards| {
                    keyboards.iter().any(|keyboard| {
                        keyboard
                            .get("name")
                            .and_then(|name| name.as_str())
                            .is_some_and(|name| name.to_lowercase().contains("virtual"))
                    })
                }),
            Self::Niri => json
                .get("names")
                .and_then(|names| names.as_array())
                .is_some_and(|names| !names.is_empty()),
        }
    }

    /// One line per output, as `status` prints them.
    pub(crate) fn outputs(self, session: &Session) -> Vec<String> {
        let args: &[&str] = match self {
            Self::Sway => &["-t", "get_outputs", "-r"],
            Self::Hyprland => &["monitors", "-j"],
            Self::Niri => &["msg", "--json", "outputs"],
        };
        let Some(output) = session.ipc(self, args).filter(|o| o.status.success()) else {
            return Vec::new();
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
            return Vec::new();
        };
        let list: Vec<&serde_json::Value> = match &json {
            serde_json::Value::Array(list) => list.iter().collect(),
            // niri: an object by output name
            serde_json::Value::Object(map) if self == Self::Niri => map.values().collect(),
            _ => return Vec::new(),
        };
        list.into_iter()
            .map(|output| match self {
                Self::Sway => {
                    let rect = output.get("rect");
                    format!(
                        "output {}: {}x{} logical at {},{}, scale {}",
                        text(output.get("name")),
                        text(rect.and_then(|rect| rect.get("width"))),
                        text(rect.and_then(|rect| rect.get("height"))),
                        text(rect.and_then(|rect| rect.get("x"))),
                        text(rect.and_then(|rect| rect.get("y"))),
                        text(output.get("scale")),
                    )
                }
                Self::Niri => {
                    let logical = output.get("logical");
                    let field = |name| text(logical.and_then(|logical| logical.get(name)));
                    format!(
                        "output {}: {}x{} logical at {},{}, scale {}",
                        text(output.get("name")),
                        field("width"),
                        field("height"),
                        field("x"),
                        field("y"),
                        field("scale"),
                    )
                }
                Self::Hyprland => format!(
                    "output {}: {}x{} at {},{}, scale {}",
                    text(output.get("name")),
                    text(output.get("width")),
                    text(output.get("height")),
                    text(output.get("x")),
                    text(output.get("y")),
                    text(output.get("scale")),
                ),
            })
            .collect()
    }
}

/// A JSON value as `jq -r` writes it in a string.
fn text(value: Option<&serde_json::Value>) -> String {
    match value {
        None | Some(serde_json::Value::Null) => "null".to_owned(),
        Some(serde_json::Value::String(text)) => text.clone(),
        // a float keeps its fraction, as the number was written: 1.0 stays 1.0
        Some(serde_json::Value::Number(number)) => number
            .as_f64()
            .filter(|_| number.is_f64())
            .map_or_else(|| number.to_string(), |float| format!("{float:?}")),
        Some(other) => other.to_string(),
    }
}

impl Session {
    /// Runs the compositor's IPC tool with `args`, for at most 5 s. `None` when it could not be
    /// started, did not answer in time (it is killed) or the compositor is not recorded.
    pub(crate) fn ipc(&self, kind: Compositor, args: &[&str]) -> Option<Output> {
        let mut command = match kind {
            Compositor::Sway => {
                // an empty -s would make swaymsg look for the live sway
                let socket = self.recorded_value("SWAYSOCK")?;
                let mut command = Command::new("swaymsg");
                command.arg("-s").arg(socket);
                command
            }
            Compositor::Hyprland => {
                let signature = self.recorded_value("HYPRLAND_INSTANCE_SIGNATURE")?;
                let program = self.recorded_value("ATRIA_TEST_HYPRCTL")?;
                let runtime = self.short_runtime()?;
                let mut command = Command::new(program);
                command
                    .env("XDG_RUNTIME_DIR", runtime)
                    .env("HYPRLAND_INSTANCE_SIGNATURE", signature);
                command
            }
            Compositor::Niri => {
                let socket = self.recorded_value("NIRI_SOCKET")?;
                let program = self.recorded_value("ATRIA_TEST_NIRI")?;
                let mut command = Command::new(program);
                command.env("NIRI_SOCKET", socket);
                command
            }
        };
        command.args(args);
        if let Some(path) = self.path(None) {
            command.env("PATH", path);
        }
        bounded(&mut command, IPC).ok().flatten()
    }
}

/// Runs `command` with its output captured; killed and `None` after `limit`.
pub(crate) fn bounded(command: &mut Command, limit: Duration) -> io::Result<Option<Output>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn_when_not_busy(command)?;
    let pid = child.id();
    let (sender, receiver) = mpsc::channel();
    let waiter = thread::spawn(move || sender.send(child.wait_with_output()));
    let result = if let Ok(output) = receiver.recv_timeout(limit) {
        Some(output?)
    } else {
        signal(pid, rustix::process::Signal::KILL);
        None
    };
    drop(waiter.join());
    Ok(result)
}

/// `command.spawn()`, tried again while its program is busy: a script written just before is
/// refused (`ETXTBSY`) while a child that another thread forked meanwhile still holds the
/// script's write descriptor, until that child execs.
fn spawn_when_not_busy(command: &mut Command) -> io::Result<std::process::Child> {
    const TRIES: u32 = 50;
    let mut tries = 1;
    loop {
        match command.spawn() {
            Err(error) if error.kind() == io::ErrorKind::ExecutableFileBusy && tries < TRIES => {
                tries += 1;
                crate::procs::nap(Duration::from_millis(20));
            }
            spawned => return spawned,
        }
    }
}

/// Whether `path` is a socket.
pub(crate) fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_float_keeps_its_fraction_as_jq_prints_it() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{"a": 1.0, "b": 1.5, "c": 3, "d": "x"}"#).expect("json");
        assert_eq!(text(json.get("a")), "1.0");
        assert_eq!(text(json.get("b")), "1.5");
        assert_eq!(text(json.get("c")), "3");
        assert_eq!(text(json.get("d")), "x");
        assert_eq!(text(json.get("e")), "null");
    }

    #[test]
    fn a_niri_session_reports_what_niri_msg_prints() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t").expect("session");
        fs::create_dir_all(session.dir()).expect("mkdir");
        let reply: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/niri/reply-outputs.json"))
                .expect("fixture");
        let outputs = reply.pointer("/Ok/Outputs").expect("outputs");
        fs::write(root.path().join("outputs.json"), outputs.to_string()).expect("outputs");
        let fake = root.path().join("niri");
        // `niri msg --json COMMAND`: a window of one output and two layouts
        let body = format!(
            "#!/bin/sh\ncase \"$3\" in\noutputs) cat {} ;;\nkeyboard-layouts) echo '{{\"names\":[\"US\",\"DE\"],\"current_idx\":0}}' ;;\n*) echo '{{}}' ;;\nesac\n",
            root.path().join("outputs.json").display()
        );
        fs::write(&fake, body).expect("script");
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).expect("chmod");
        fs::write(
            session.dir().join("env"),
            format!("NIRI_SOCKET=/s\nATRIA_TEST_NIRI={}\n", fake.display()),
        )
        .expect("env");
        assert_eq!(session.compositor(), Some(Compositor::Niri));
        assert!(session.running());
        assert!(Compositor::Niri.seat_has_keyboard(&session));
        assert_eq!(
            Compositor::Niri.outputs(&session),
            ["output winit: 1276x693 logical at 0,0, scale 1.0"]
        );
    }

    #[test]
    fn a_command_that_hangs_is_killed_after_the_limit() {
        let mut command = Command::new("sleep");
        command.arg("30");
        let started = std::time::Instant::now();
        let output = bounded(&mut command, Duration::from_millis(200)).expect("spawn");
        assert!(output.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_script_still_open_for_writing_runs_once_it_is_closed() {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("script");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&path)
            .expect("script");
        file.write_all(b"#!/bin/sh\necho up\n").expect("write");
        // as a child forked meanwhile would hold it until it execs
        let holder = thread::spawn(move || {
            crate::procs::nap(Duration::from_millis(100));
            drop(file);
        });
        let output = bounded(&mut Command::new(&path), Duration::from_secs(5))
            .expect("spawn")
            .expect("answered");
        holder.join().expect("holder");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "up\n");
    }

    #[test]
    fn a_command_that_answers_returns_its_output() {
        let mut command = Command::new("echo");
        command.arg("up");
        let output = bounded(&mut command, Duration::from_secs(5))
            .expect("spawn")
            .expect("answer");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "up\n");
    }
}
