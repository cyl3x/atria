//! A session: its directory, its compositor and the commands that run inside it.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::compositor::Compositor;
use crate::env::Environment;
use crate::error::Error;
use crate::procs::{MARKER, Procs};

/// A headless session, `<root>/<name>`, which may or may not be running. It is cheap to clone and
/// holds no process: everything it knows about a running session is in its directory and in the
/// processes that carry its marker.
#[derive(Clone, Debug)]
pub struct Session {
    root: PathBuf,
    name: String,
    dir: PathBuf,
    tool_dirs: Vec<PathBuf>,
    pub(crate) procs: Procs,
}

/// Whether `name` is a session name: it becomes a path that `start` deletes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Session {
    /// The session `name` under `root` (the command's is `$XDG_RUNTIME_DIR/atria-headless`).
    pub fn new(root: impl Into<PathBuf>, name: &str) -> Result<Self, Error> {
        if !valid_name(name) {
            return Err(Error::invalid("a session name is letters, digits, - and _"));
        }
        let root = root.into();
        Ok(Self {
            dir: root.join(name),
            root,
            name: name.to_owned(),
            tool_dirs: Vec::new(),
            procs: Procs::system(),
        })
    }

    /// The session this process runs in, from its `ATRIA_TEST_HEADLESS`; `None` outside one.
    pub fn current() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os(MARKER)?);
        let name = dir.file_name()?.to_str()?.to_owned();
        Self::new(dir.parent()?, &name).ok()
    }

    /// Directories the session's tools (`headless-input`, `headless-fakes`) are looked up in before
    /// the `PATH`, for the session's own processes and for [`command`](Self::command).
    #[must_use]
    pub fn with_tool_dirs(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        self.tool_dirs = dirs.into_iter().collect();
        self
    }

    /// A session whose `/proc` is the directory `proc`, for tests that fake the processes.
    #[must_use]
    pub fn with_proc_root(mut self, proc: impl Into<PathBuf>) -> Self {
        self.procs = Procs::at(proc);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The directory holding the sessions.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The processes that carry the session's marker, except this one.
    pub fn pids(&self) -> Vec<u32> {
        self.procs.of(&self.dir)
    }

    /// The `KEY=value` lines `start` recorded once the compositor was up.
    pub(crate) fn recorded(&self) -> Vec<(String, String)> {
        fs::read_to_string(self.dir.join("env"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(key, _)| !key.is_empty())
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    }

    pub(crate) fn recorded_value(&self, key: &str) -> Option<String> {
        self.recorded()
            .into_iter()
            .find(|(name, value)| name == key && !value.is_empty())
            .map(|(_, value)| value)
    }

    /// The short runtime directory of a nested session (Hyprland or niri).
    pub(crate) fn short_runtime(&self) -> Option<PathBuf> {
        let text = fs::read_to_string(self.dir.join("short-runtime")).ok()?;
        let text = text.trim_end_matches('\n');
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// Which compositor the session runs, once `start` recorded it.
    pub fn compositor(&self) -> Option<Compositor> {
        if self.recorded_value("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            Some(Compositor::Hyprland)
        } else if self.recorded_value("NIRI_SOCKET").is_some() {
            Some(Compositor::Niri)
        } else {
            self.recorded_value("SWAYSOCK").map(|_| Compositor::Sway)
        }
    }

    /// Whether the compositor answers within 5 s.
    pub fn running(&self) -> bool {
        self.compositor().is_some_and(|kind| kind.answers(self))
    }

    /// `PATH` for the session's processes: `hyprctl_dir`, the tool directories, then the caller's.
    pub(crate) fn path(&self, hyprctl_dir: Option<&Path>) -> Option<OsString> {
        let mut dirs: Vec<PathBuf> = hyprctl_dir.map(Path::to_path_buf).into_iter().collect();
        dirs.extend(self.tool_dirs.iter().cloned());
        if dirs.is_empty() {
            return None;
        }
        if let Some(path) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path));
        }
        std::env::join_paths(dirs).ok()
    }

    /// The environment a process of the session has, for the compositor `kind`; `hyprctl_dir`
    /// is the directory of a Hyprland session's `hyprctl`.
    pub(crate) fn services_env(
        &self,
        kind: Compositor,
        short: Option<&Path>,
        hyprctl_dir: Option<&Path>,
    ) -> Environment {
        let mut env = Environment::services(&self.dir, kind, short);
        if let Some(path) = self.path(hyprctl_dir) {
            env = env.with("PATH", path);
        }
        env
    }

    /// The environment of a command run in the running session.
    pub fn environment(&self) -> Result<Environment, Error> {
        let kind = self
            .compositor()
            .filter(|_| self.running())
            .ok_or_else(|| Error::NotRunning {
                name: self.name.clone(),
            })?;
        let mut env = Environment::for_run(
            &self.dir,
            kind,
            self.short_runtime().as_deref(),
            &self.recorded(),
        );
        let hyprctl = self.recorded_value("ATRIA_TEST_HYPRCTL").map(PathBuf::from);
        let hyprctl_dir = hyprctl.as_deref().and_then(Path::parent);
        if let Some(path) = self.path(hyprctl_dir.filter(|_| kind == Compositor::Hyprland)) {
            env = env.with("PATH", path);
        }
        // a command with the machine's system bus could lock, suspend or approve things on it
        let own = format!("unix:path={}/system-bus", self.dir.display());
        if env.get("DBUS_SYSTEM_BUS_ADDRESS") != Some(OsStr::new(&own)) {
            return Err(Error::SystemBus);
        }
        Ok(env)
    }

    /// A command that runs inside the session: its environment, without the live desktop's
    /// variables. Convert it with `tokio::process::Command::from` to run it asynchronously.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Result<Command, Error> {
        let env = self.environment()?;
        let mut command = Command::new(program);
        env.apply(&mut command);
        Ok(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn a_name_is_letters_digits_dash_and_underscore() {
        for good in ["default", "e2e42-0", "a_b-C9"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "a/b", "..", "a b", "a.b", "ä", "a\n"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(Session::new("/r", "a/b").is_err());
    }

    #[test]
    fn the_current_session_is_the_marker_directory() {
        // the process's own environment is shared with other tests: read the parts directly
        let dir = PathBuf::from("/run/user/1/atria-headless/e2e1-0");
        let session = Session::new(dir.parent().unwrap_or(Path::new("/")), "e2e1-0");
        assert!(session.is_ok_and(|session| session.dir() == dir && session.name() == "e2e1-0"));
    }

    #[test]
    fn the_tool_directories_come_first_on_the_path() {
        let session = Session::new("/r", "t")
            .expect("session")
            .with_tool_dirs([PathBuf::from("/t/debug")]);
        let env = session.services_env(Compositor::Sway, None, None);
        let path = env.get("PATH").expect("a path");
        let first = std::env::split_paths(path).next();
        assert_eq!(first, Some(PathBuf::from("/t/debug")));
        // none given: the caller's path is left alone
        let plain = Session::new("/r", "t").expect("session");
        assert_eq!(
            plain.services_env(Compositor::Sway, None, None).get("PATH"),
            None
        );
    }

    #[test]
    fn a_hyprland_sessions_hyprctl_directory_comes_first_on_the_path() {
        let session = Session::new("/r", "t")
            .expect("session")
            .with_tool_dirs([PathBuf::from("/t/debug")]);
        let env = session.services_env(Compositor::Hyprland, None, Some(Path::new("/h/bin")));
        let dirs: Vec<PathBuf> = std::env::split_paths(env.get("PATH").expect("a path"))
            .take(2)
            .collect();
        assert_eq!(dirs, [PathBuf::from("/h/bin"), PathBuf::from("/t/debug")]);
    }

    #[test]
    fn a_session_that_was_not_started_is_not_running() {
        let root = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t").expect("session");
        assert!(!session.running());
        assert_matches!(session.command("true"), Err(Error::NotRunning { .. }));
        assert_eq!(session.compositor(), None);
    }

    #[test]
    fn the_env_file_tells_the_compositor() {
        let root = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t").expect("session");
        fs::create_dir(session.dir()).expect("mkdir");
        fs::write(
            session.dir().join("env"),
            "WAYLAND_DISPLAY=wayland-1\nSWAYSOCK=/s\n",
        )
        .expect("env");
        assert_eq!(session.compositor(), Some(Compositor::Sway));
        fs::write(
            session.dir().join("env"),
            "WAYLAND_DISPLAY=wayland-1\nHYPRLAND_INSTANCE_SIGNATURE=abc\n",
        )
        .expect("env");
        assert_eq!(session.compositor(), Some(Compositor::Hyprland));
        fs::write(
            session.dir().join("env"),
            "WAYLAND_DISPLAY=wayland-1\nNIRI_SOCKET=/s/niri.sock\n",
        )
        .expect("env");
        assert_eq!(session.compositor(), Some(Compositor::Niri));
    }
}
