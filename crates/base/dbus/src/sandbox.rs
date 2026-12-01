//! Whether a bus connection belongs to a Flatpak or Snap sandbox: the one rule every service shares
//! for what a sandboxed sender may name (a file path it can't read itself).

use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::OFlags;
use zbus::Connection;
use zbus::fdo;
use zbus::names::BusName;

/// What is known of a sandboxed process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// The application the sandbox belongs to, as its desktop entry names it: the Flatpak
    /// application id, or `<snap>_<app>` for a Snap. `None` when the sandbox gives none.
    pub app_id: Option<String>,
}

/// The sandbox the connection `sender` (a unique name) runs in, `None` outside one. Also a sandbox
/// without an id when it can't be told: the bus gives no process id, or the process is gone or
/// can't be looked at. `proc` is where `/proc` is; the `/proc` read runs off the services thread.
pub async fn sandbox_of(connection: &Connection, sender: &str, proc: &Path) -> Option<Sandbox> {
    let Some(pid) = process_of(connection, sender).await else {
        return Some(Sandbox::default());
    };
    let proc = proc.to_owned();
    atria_core::spawn_blocking(move || sandbox_in(&proc, pid))
        .await
        .unwrap_or_else(|_failed| Some(Sandbox::default()))
}

/// Whether the connection `sender` runs in a Flatpak or Snap sandbox. Also true when that can't be
/// told (see [`sandbox_of`]).
pub async fn is_sandboxed(connection: &Connection, sender: &str, proc: &Path) -> bool {
    sandbox_of(connection, sender, proc).await.is_some()
}

/// The process id the bus knows for the connection `sender`.
async fn process_of(connection: &Connection, sender: &str) -> Option<u32> {
    let bus = fdo::DBusProxy::new(connection).await.ok()?;
    let name = BusName::try_from(sender).ok()?;
    bus.get_connection_credentials(name)
        .await
        .ok()?
        .process_id()
}

/// Whether process `pid` has `/.flatpak-info` at its root: Flatpak puts it into every sandbox, and
/// xdg-desktop-portal looks for it the same way. A root that can't be looked at (the process
/// exited, or isn't ours to see) counts as a sandbox.
fn in_flatpak(proc: &Path, pid: u32) -> bool {
    let root = root_of(proc, pid);
    if std::fs::metadata(&root).is_err() {
        return true;
    }
    match std::fs::metadata(root.join(".flatpak-info")) {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// The sandbox of process `pid`: Flatpak, or a `snap.*` unit in its cgroup, which is how
/// xdg-desktop-portal tells Snap apps (their root is the host's).
fn sandbox_in(proc: &Path, pid: u32) -> Option<Sandbox> {
    if in_flatpak(proc, pid) {
        return Some(Sandbox {
            app_id: flatpak_app_id(proc, pid),
        });
    }
    snap_unit(proc, pid).map(|unit| Sandbox {
        app_id: snap_app_id(&unit),
    })
}

/// The `snap.*` unit in the cgroup of process `pid`, such as `snap.firefox.firefox-<uuid>.scope`.
fn snap_unit(proc: &Path, pid: u32) -> Option<String> {
    let file = std::fs::File::open(proc.join(pid.to_string()).join("cgroup")).ok()?;
    let mut cgroups = String::new();
    file.take(INFO_CAP).read_to_string(&mut cgroups).ok()?;
    cgroups
        .lines()
        .flat_map(|line| line.rsplit('/'))
        .find(|unit| unit.starts_with("snap.") && unit.strip_suffix(".scope").is_some())
        .map(str::to_owned)
}

/// `<snap>_<app>` of a unit like `snap.firefox.firefox-<uuid>.scope`, the name of the snap's
/// desktop entry. `None` for a unit that isn't an app's, such as a hook.
fn snap_app_id(unit: &str) -> Option<String> {
    let tag = unit.strip_prefix("snap.")?.strip_suffix(".scope")?;
    // the uuid snap-confine appends: `-` and 36 characters
    let tag = match tag.len().checked_sub(37) {
        Some(at) if tag.get(at..=at) == Some("-") => tag.get(..at)?,
        _ => tag,
    };
    let (snap, app) = tag.split_once('.')?;
    (!snap.is_empty() && !app.is_empty() && !app.contains('.')).then(|| format!("{snap}_{app}"))
}

fn root_of(proc: &Path, pid: u32) -> PathBuf {
    proc.join(pid.to_string()).join("root")
}

/// The most of a `.flatpak-info` read: Flatpak writes a few hundred bytes.
const INFO_CAP: u64 = 64 * 1024;

/// The Flatpak application id of process `pid` (such as `org.mozilla.firefox`): `name` in the
/// `[Application]` group of the `/.flatpak-info` at its root. `None` for a process outside a
/// sandbox, one that is gone or can't be looked at, and a file that names none or isn't a regular
/// file. `proc` is where `/proc` is. It reads files without async: call it off the services
/// thread.
#[must_use]
pub fn flatpak_app_id(proc: &Path, pid: u32) -> Option<String> {
    // not blocking, so a FIFO in its place gives nothing instead of holding this thread
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OFlags::NONBLOCK.bits().cast_signed())
        .open(root_of(proc, pid).join(".flatpak-info"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut info = String::new();
    file.take(INFO_CAP).read_to_string(&mut info).ok()?;
    application_name(&info)
}

/// `name` of the `[Application]` group of a key file.
fn application_name(info: &str) -> Option<String> {
    let mut in_application = false;
    for line in info.lines().map(str::trim) {
        if line.starts_with('[') {
            in_application = line == "[Application]";
        } else if in_application
            && let Some(name) = line
                .strip_prefix("name")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
        {
            let name = name.trim();
            return (!name.is_empty()).then(|| name.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;

    use atria_test_support::PrivateBus;

    use super::*;

    #[test]
    fn a_root_with_the_flatpak_marker_is_a_sandbox_and_one_without_is_not() {
        let proc = tempfile::tempdir().unwrap();
        let root = |pid: &str| proc.path().join(pid).join("root");
        fs::create_dir_all(root("10")).unwrap();
        fs::write(root("10").join(".flatpak-info"), "").unwrap();
        fs::create_dir_all(root("11")).unwrap();

        assert!(sandbox_in(proc.path(), 10).is_some());
        assert!(sandbox_in(proc.path(), 11).is_none());
        assert!(
            sandbox_in(proc.path(), 12).is_some(),
            "a process that is gone"
        );
    }

    #[test]
    fn a_process_in_a_snap_unit_is_a_sandbox_and_other_units_are_not() {
        let proc = tempfile::tempdir().unwrap();
        let process = |pid: &str, cgroup: &str| {
            let dir = proc.path().join(pid);
            fs::create_dir_all(dir.join("root")).unwrap();
            fs::write(dir.join("cgroup"), cgroup).unwrap();
        };
        process(
            "10",
            "0::/user.slice/app.slice/snap.chromium.chromium-1f.scope\n",
        );
        process("11", "0::/user.slice/app.slice/app-firefox-1f.scope\n");
        process("12", "0::/user.slice/snapd.service\n");

        assert!(sandbox_in(proc.path(), 10).is_some());
        assert!(sandbox_in(proc.path(), 11).is_none());
        assert!(sandbox_in(proc.path(), 12).is_none());
    }

    #[test]
    fn a_snap_unit_names_the_snaps_desktop_entry() {
        let uuid = "0a1b2c3d-0000-4000-8000-0123456789ab";
        let id = |unit: &str| snap_app_id(unit);
        assert_eq!(
            id(&format!("snap.firefox.firefox-{uuid}.scope")).as_deref(),
            Some("firefox_firefox")
        );
        assert_eq!(
            id(&format!("snap.my-snap.my-app-{uuid}.scope")).as_deref(),
            Some("my-snap_my-app")
        );
        assert_eq!(id("snap.snap.app.scope").as_deref(), Some("snap_app"));
        assert_eq!(id(&format!("snap.a.hook.install-{uuid}.scope")), None);
        assert_eq!(id("snap.a.scope"), None);
    }

    #[test]
    fn the_application_id_is_the_name_in_the_application_group() {
        let info =
            "[Instance]\nname=not-this\n\n[Application]\nname=org.mozilla.firefox\nruntime=x\n";
        assert_eq!(
            application_name(info).as_deref(),
            Some("org.mozilla.firefox")
        );
        assert_eq!(
            application_name("[Application]\nname = a.b\n").as_deref(),
            Some("a.b")
        );
        assert_eq!(application_name("[Instance]\nname=a.b\n"), None);
        assert_eq!(application_name("[Application]\nname=\n"), None);
        assert_eq!(application_name(""), None);
    }

    #[test]
    fn a_process_in_a_sandbox_gives_its_application_id_and_others_give_none() {
        let proc = tempfile::tempdir().unwrap();
        let root = |pid: &str| proc.path().join(pid).join("root");
        fs::create_dir_all(root("10")).unwrap();
        fs::write(
            root("10").join(".flatpak-info"),
            "[Application]\nname=org.example.App\n",
        )
        .unwrap();
        fs::create_dir_all(root("11")).unwrap();
        fs::create_dir_all(root("13")).unwrap();
        fs::write(root("13").join(".flatpak-info"), "garbage").unwrap();

        assert_eq!(
            flatpak_app_id(proc.path(), 10).as_deref(),
            Some("org.example.App")
        );
        assert_eq!(flatpak_app_id(proc.path(), 11), None, "no marker");
        assert_eq!(
            flatpak_app_id(proc.path(), 12),
            None,
            "a process that is gone"
        );
        assert_eq!(
            flatpak_app_id(proc.path(), 13),
            None,
            "a marker that names none"
        );
    }

    #[test]
    fn a_fifo_in_place_of_the_marker_gives_no_id_and_blocks_nothing() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};

        let proc = tempfile::tempdir().unwrap();
        let root = proc.path().join("10").join("root");
        fs::create_dir_all(&root).unwrap();
        mknodat(
            CWD,
            root.join(".flatpak-info"),
            FileType::Fifo,
            Mode::RUSR | Mode::WUSR,
            0,
        )
        .unwrap();

        let (done, answer) = std::sync::mpsc::channel();
        let path = proc.path().to_owned();
        std::thread::spawn(move || done.send(flatpak_app_id(&path, 10)).unwrap_or_default());
        let answer = answer.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(answer, Ok(None), "the read waited for a writer");
    }

    #[tokio::test]
    async fn the_bus_names_the_process_of_a_connection() {
        let bus = PrivateBus::start();
        let connection = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        let unique = connection.unique_name().unwrap().to_string();
        assert_eq!(
            process_of(&connection, &unique).await,
            Some(std::process::id())
        );
        assert!(!is_sandboxed(&connection, &unique, Path::new("/proc")).await);
        assert!(
            is_sandboxed(&connection, ":1.99999", Path::new("/proc")).await,
            "an unknown connection can't be shown not to be"
        );
    }
}
