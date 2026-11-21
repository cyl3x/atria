use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use tempfile::TempDir;

/// A `dbus-daemon` of the test's own: a config that reads nothing from `/etc`, so no test reaches
/// the user's or the system's bus; killed on drop.
///
/// It listens at a fixed path, so [`restart`](Self::restart) brings it back at the same address.
#[derive(Debug)]
pub struct PrivateBus {
    dir: TempDir,
    daemon: Option<Child>,
    /// Where clients connect.
    pub address: String,
}

impl PrivateBus {
    /// A bus that activates no services.
    ///
    /// # Panics
    ///
    /// When `dbus-daemon` isn't on `PATH` or doesn't print its address.
    #[must_use]
    pub fn start() -> Self {
        Self::with_services(&[])
    }

    /// A bus that starts each `(name, command)` when a call names it (D-Bus activation).
    ///
    /// # Panics
    ///
    /// As [`start`](Self::start).
    #[must_use]
    pub fn with_services(services: &[(&str, String)]) -> Self {
        let dir = TempDir::new().unwrap();
        let services_dir = dir.path().join("services");
        fs::create_dir(&services_dir).unwrap();
        for (name, command) in services {
            fs::write(
                services_dir.join(format!("{name}.service")),
                format!("[D-BUS Service]\nName={name}\nExec={command}\n"),
            )
            .unwrap();
        }
        let address = format!("unix:path={}", dir.path().join("bus").display());
        let mut bus = Self {
            dir,
            daemon: None,
            address,
        };
        bus.restart();
        bus
    }

    /// Starts the daemon again at the same address, after [`stop`](Self::stop).
    ///
    /// # Panics
    ///
    /// As [`start`](Self::start).
    pub fn restart(&mut self) {
        let config = self.dir.path().join("bus.conf");
        fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>{}</listen>
  <auth>EXTERNAL</auth>
  <servicedir>{}</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                self.address,
                self.dir.path().join("services").display(),
            ),
        )
        .unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .arg("--nofork")
            .arg("--print-address")
            .arg(format!("--config-file={}", config.display()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("these tests need dbus-daemon on PATH");
        // printed once it listens
        let mut printed = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut printed)
            .unwrap();
        assert!(printed.starts_with("unix:"), "{printed:?}");
        self.daemon = Some(daemon);
    }

    /// Kills the daemon; the address stays reserved for [`restart`](Self::restart).
    ///
    /// # Panics
    ///
    /// When the killed daemon can't be waited for.
    pub fn stop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            // it may have exited already; either way it's gone
            daemon.kill().unwrap_or_default();
            daemon.wait().unwrap();
        }
        fs::remove_file(self.dir.path().join("bus")).unwrap_or_default();
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        self.stop();
    }
}
