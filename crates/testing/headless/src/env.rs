//! The environment of the session's processes: what leads away from the live desktop is cleared,
//! what points at the session is set, and the values `start` recorded in `env` come last.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

use crate::compositor::Compositor;

/// Variables of the live desktop: services the buses start inherit them, and a portal would draw
/// file choosers on the user's screen. `JOURNAL_STREAM` is the live session's journal, where a log
/// file is wanted.
const LIVE: [&str; 6] = [
    "WAYLAND_DISPLAY",
    "SWAYSOCK",
    "I3SOCK",
    "NIRI_SOCKET",
    "DISPLAY",
    "JOURNAL_STREAM",
];

/// Variables set and unset in order; the last operation on a name wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    vars: Vec<(OsString, Option<OsString>)>,
}

impl Environment {
    fn set(&mut self, key: &str, value: impl Into<OsString>) {
        self.vars.push((key.into(), Some(value.into())));
    }

    fn unset(&mut self, key: &str) {
        self.vars.push((key.into(), None));
    }

    /// What every process of the session sees, for the session in `dir`. The private runtime
    /// directory holds its display and session bus; `short_runtime` replaces it where a socket
    /// path must be short (Hyprland's add 90 bytes to it, and a socket path is at most 107).
    pub(crate) fn services(
        dir: &Path,
        compositor: Compositor,
        short_runtime: Option<&Path>,
    ) -> Self {
        let mut env = Self::default();
        for key in LIVE {
            env.unset(key);
        }
        let runtime = dir.join("runtime");
        let in_runtime = |name: &str| runtime.join(name);
        env.set("XDG_RUNTIME_DIR", runtime.as_os_str());
        env.set("XDG_STATE_HOME", dir.join("state"));
        env.set(
            "DBUS_SESSION_BUS_ADDRESS",
            path_value("unix:path=", &in_runtime("bus")),
        );
        env.set(
            "DBUS_SYSTEM_BUS_ADDRESS",
            path_value("unix:path=", &dir.join("system-bus")),
        );
        env.set("XDG_CURRENT_DESKTOP", compositor.desktop());
        env.set("XDG_SESSION_TYPE", "wayland");
        // an absolute remote: PipeWire clients skip their fallback to the system-wide /run/pipewire
        env.set("PIPEWIRE_RUNTIME_DIR", runtime.as_os_str());
        env.set("PIPEWIRE_REMOTE", in_runtime("pipewire-0"));
        // each would point the daemon at another config or socket name than the session's
        for key in [
            "PIPEWIRE_CONFIG_NAME",
            "PIPEWIRE_CONFIG_PREFIX",
            "PIPEWIRE_CORE",
        ] {
            env.unset(key);
        }
        // a caller under systemd passes its notify socket on: the shell's one-shot RESTART_RESET
        // would reach the user's systemd and be a wakeup inside an idle window
        env.unset("NOTIFY_SOCKET");
        // `stop` finds the session's processes by this, and only by this
        env.set("ATRIA_TEST_HEADLESS", dir.as_os_str());
        // the bluetooth service reads and unblocks rfkill there instead of the machine's
        // /dev/rfkill; the rfkill fake listens there, and the service runs without rfkill while
        // none does
        env.set("ATRIA_TEST_RFKILL", in_runtime("rfkill"));
        // the backlight service reads the fakes' directory and uevent socket there, never the
        // machine's /sys/class/backlight and kernel uevents: a brightness change on the desktop
        // would otherwise flash the session's OSD and break the idle gate
        env.set("ATRIA_TEST_BACKLIGHT_SYSFS", in_runtime("backlight"));
        env.set("ATRIA_TEST_BACKLIGHT_UEVENTS", in_runtime("backlight.sock"));
        // and the keyboard backlights from the fakes' leds directory, never /sys/class/leds
        env.set("ATRIA_TEST_LEDS_SYSFS", in_runtime("leds"));
        // the system service reads the fakes' hwmon tree there, never the machine's
        // /sys/class/hwmon
        env.set("ATRIA_TEST_SYSTEM_SYSFS", in_runtime("sys"));
        // the greeter service reaches the fake greetd there; without the fake it finds no socket
        env.set("GREETD_SOCK", in_runtime("greetd.sock"));
        // the pad service reads fake controllers there, never the machine's /dev/input; the
        // runtime keeps the service off without it, and off for a display outside the session,
        // since desktop mode would make a pointer on that desktop
        env.set("ATRIA_TEST_PAD_CONTROLLERS", in_runtime("input"));
        // the lock keys follow the keyboards' event devices there (an empty directory), never the
        // machine's /dev/input: its real LEDs would reach `Keyboard` in every test
        env.set("ATRIA_TEST_KEYBOARDS", in_runtime("keyboards"));
        if let Some(short) = short_runtime {
            env.set("XDG_RUNTIME_DIR", short.as_os_str());
        }
        env
    }

    /// What a command run in the session sees: the services' environment, then the `env` file's
    /// values (the display, and a Hyprland session's signature and tools).
    pub(crate) fn for_run(
        dir: &Path,
        compositor: Compositor,
        short_runtime: Option<&Path>,
        recorded: &[(String, String)],
    ) -> Self {
        let mut env = Self::services(dir, compositor, short_runtime);
        for (key, value) in recorded {
            env.set(key, value.as_str());
        }
        env
    }

    pub(crate) fn with(mut self, key: &str, value: impl Into<OsString>) -> Self {
        self.set(key, value);
        self
    }

    /// The value a variable has once everything is applied; `None` when it is unset or never set.
    pub fn get(&self, key: &str) -> Option<&OsStr> {
        self.vars
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| value.as_deref())
    }

    /// Whether the variable is unset on purpose.
    pub fn is_unset(&self, key: &str) -> bool {
        self.vars
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .is_some_and(|(_, value)| value.is_none())
    }

    pub(crate) fn apply(&self, command: &mut Command) {
        for (key, value) in &self.vars {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
    }
}

fn path_value(prefix: &str, path: &Path) -> OsString {
    let mut value = OsString::from(prefix);
    value.push(path);
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: Option<&OsStr>) -> Option<String> {
        value.map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn a_session_points_every_variable_at_its_directory() {
        let env = Environment::services(Path::new("/r/atria-headless/t"), Compositor::Sway, None);
        let want = [
            ("XDG_RUNTIME_DIR", "/r/atria-headless/t/runtime"),
            ("XDG_STATE_HOME", "/r/atria-headless/t/state"),
            (
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/r/atria-headless/t/runtime/bus",
            ),
            (
                "DBUS_SYSTEM_BUS_ADDRESS",
                "unix:path=/r/atria-headless/t/system-bus",
            ),
            ("XDG_CURRENT_DESKTOP", "sway"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("PIPEWIRE_RUNTIME_DIR", "/r/atria-headless/t/runtime"),
            ("PIPEWIRE_REMOTE", "/r/atria-headless/t/runtime/pipewire-0"),
            ("ATRIA_TEST_HEADLESS", "/r/atria-headless/t"),
            ("ATRIA_TEST_RFKILL", "/r/atria-headless/t/runtime/rfkill"),
            (
                "ATRIA_TEST_BACKLIGHT_SYSFS",
                "/r/atria-headless/t/runtime/backlight",
            ),
            (
                "ATRIA_TEST_BACKLIGHT_UEVENTS",
                "/r/atria-headless/t/runtime/backlight.sock",
            ),
            ("ATRIA_TEST_LEDS_SYSFS", "/r/atria-headless/t/runtime/leds"),
            ("ATRIA_TEST_SYSTEM_SYSFS", "/r/atria-headless/t/runtime/sys"),
            ("GREETD_SOCK", "/r/atria-headless/t/runtime/greetd.sock"),
            (
                "ATRIA_TEST_PAD_CONTROLLERS",
                "/r/atria-headless/t/runtime/input",
            ),
            (
                "ATRIA_TEST_KEYBOARDS",
                "/r/atria-headless/t/runtime/keyboards",
            ),
        ];
        for (key, value) in want {
            assert_eq!(text(env.get(key)).as_deref(), Some(value), "{key}");
        }
    }

    #[test]
    fn what_leads_to_the_live_desktop_is_unset() {
        let env = Environment::services(Path::new("/r/t"), Compositor::Sway, None);
        for key in [
            "WAYLAND_DISPLAY",
            "SWAYSOCK",
            "I3SOCK",
            "NIRI_SOCKET",
            "DISPLAY",
            "JOURNAL_STREAM",
            "PIPEWIRE_CONFIG_NAME",
            "PIPEWIRE_CONFIG_PREFIX",
            "PIPEWIRE_CORE",
            "NOTIFY_SOCKET",
        ] {
            assert!(env.is_unset(key), "{key}");
            assert_eq!(env.get(key), None, "{key}");
        }
    }

    #[test]
    fn the_env_files_values_come_on_top() {
        let recorded = [
            ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
            (
                "SWAYSOCK".to_owned(),
                "/r/t/runtime/sway-ipc.sock".to_owned(),
            ),
        ];
        let env = Environment::for_run(Path::new("/r/t"), Compositor::Sway, None, &recorded);
        assert_eq!(
            text(env.get("WAYLAND_DISPLAY")).as_deref(),
            Some("wayland-1")
        );
        assert_eq!(
            text(env.get("SWAYSOCK")).as_deref(),
            Some("/r/t/runtime/sway-ipc.sock")
        );
        // still cleared: the file does not record them
        assert!(env.is_unset("I3SOCK"));
        assert!(env.is_unset("DISPLAY"));
    }

    #[test]
    fn a_value_with_an_equals_sign_keeps_it() {
        let recorded = [("A".to_owned(), "b=c".to_owned())];
        let env = Environment::for_run(Path::new("/r/t"), Compositor::Sway, None, &recorded);
        assert_eq!(text(env.get("A")).as_deref(), Some("b=c"));
    }

    #[test]
    fn hyprland_says_so_and_runs_in_a_short_runtime_directory() {
        let env = Environment::services(
            Path::new("/r/t"),
            Compositor::Hyprland,
            Some(Path::new("/tmp/ahy.abc123")),
        );
        assert_eq!(
            text(env.get("XDG_CURRENT_DESKTOP")).as_deref(),
            Some("Hyprland")
        );
        assert_eq!(
            text(env.get("XDG_RUNTIME_DIR")).as_deref(),
            Some("/tmp/ahy.abc123")
        );
        // the other paths stay under the session's runtime link
        assert_eq!(
            text(env.get("DBUS_SESSION_BUS_ADDRESS")).as_deref(),
            Some("unix:path=/r/t/runtime/bus")
        );
    }

    #[test]
    fn niri_says_so_and_runs_in_a_short_runtime_directory() {
        let env = Environment::services(
            Path::new("/r/t"),
            Compositor::Niri,
            Some(Path::new("/tmp/ahy.abc123")),
        );
        assert_eq!(
            text(env.get("XDG_CURRENT_DESKTOP")).as_deref(),
            Some("niri")
        );
        assert_eq!(
            text(env.get("XDG_RUNTIME_DIR")).as_deref(),
            Some("/tmp/ahy.abc123")
        );
    }

    #[test]
    fn a_command_gets_the_sets_and_the_unsets() {
        let env = Environment::services(Path::new("/r/t"), Compositor::Sway, None);
        let mut command = Command::new("true");
        command.env("WAYLAND_DISPLAY", "live").env("KEEP", "1");
        env.apply(&mut command);
        let envs: Vec<_> = command.get_envs().collect();
        let find = |key: &str| {
            envs.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
        };
        assert_eq!(find("WAYLAND_DISPLAY"), Some(None));
        assert_eq!(find("KEEP"), Some(Some("1".to_owned())));
        assert_eq!(find("ATRIA_TEST_HEADLESS"), Some(Some("/r/t".to_owned())));
    }
}
