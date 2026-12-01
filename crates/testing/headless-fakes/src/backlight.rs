//! A fake backlight class directory, standing in for `/sys/class/backlight` and the kernel's
//! uevents, and a fake leds class directory for the keyboard backlights: the session's backlight
//! service reads the devices here, never the machine's, so a brightness change on the desktop
//! doesn't reach a test. Not on a bus: the files are the interface, and
//! `headless-fakes backlight set` writes one and sends the `change` uevent the kernel sends for a
//! write through sysfs. The backlight service's tests play the kernel with the same [`Sysfs`]. The
//! leds class sends no uevent for a brightness write, and a regular file can't be polled as
//! `brightness_hw_changed` can, so a keyboard's change reaches the shell only through its own
//! writes, and in a test through [`Sysfs::hw_change`].

use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

use rustix::fs::{CWD, FileType, Mode, mknodat};
use serde::Deserialize;
use tracing::{info, warn};

use crate::Error;
use crate::control::{Fake, Plain, Registry};
use crate::faults::Tape;

/// The `[backlight]` section: the devices the directory starts with.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    #[serde(default)]
    device: Vec<Device>,
    /// The keyboard backlights, LEDs of the leds class.
    #[serde(default)]
    keyboard: Vec<Keyboard>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Keyboard {
    /// The LED's name, containing `kbd_backlight`.
    name: String,
    max: u32,
    brightness: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Device {
    name: String,
    /// The class's interface type: `firmware`, `platform` or `raw`.
    #[serde(default = "raw")]
    kind: String,
    max: u32,
    brightness: u32,
}

fn raw() -> String {
    "raw".to_owned()
}

/// The directory standing in for `/sys/class/backlight`; the session exports it as
/// `ATRIA_TEST_BACKLIGHT_SYSFS`.
pub(crate) fn directory(session: &Path) -> PathBuf {
    session.join("runtime/backlight")
}

/// The directory standing in for `/sys/class/leds`; the session exports it as
/// `ATRIA_TEST_LEDS_SYSFS`.
pub(crate) fn leds_directory(session: &Path) -> PathBuf {
    session.join("runtime/leds")
}

/// The socket the service listens on for uevents; the session exports it as
/// `ATRIA_TEST_BACKLIGHT_UEVENTS`.
pub(crate) fn uevent_socket(session: &Path) -> PathBuf {
    session.join("runtime/backlight.sock")
}

/// A backlight or leds class directory and the kernel's part: uevents sent to a socket after each
/// change.
#[derive(Debug)]
pub struct Sysfs {
    root: PathBuf,
    uevents: PathBuf,
    kernel: UnixDatagram,
    /// The class's subsystem: `backlight` or `leds`.
    subsystem: &'static str,
}

impl Sysfs {
    /// The class directory `root`, whose changes are announced to the Unix datagram socket at
    /// `uevents`. Touches nothing until [`reset`](Self::reset) or a change.
    ///
    /// # Errors
    ///
    /// When the sending socket can't be made.
    pub fn at(root: PathBuf, uevents: PathBuf) -> io::Result<Self> {
        Ok(Self {
            root,
            uevents,
            kernel: UnixDatagram::unbound()?,
            subsystem: "backlight",
        })
    }

    /// Like [`at`](Self::at), for the leds class directory: its devices have no `type`, and a
    /// write sends no uevent.
    ///
    /// # Errors
    ///
    /// When the sending socket can't be made.
    pub fn leds(root: PathBuf, uevents: PathBuf) -> io::Result<Self> {
        Ok(Self {
            subsystem: "leds",
            ..Self::at(root, uevents)?
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn uevents(&self) -> &Path {
        &self.uevents
    }

    /// An empty directory, replacing what an earlier run left.
    ///
    /// # Errors
    ///
    /// When the directory can't be removed or made.
    pub fn reset(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.root) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => return Err(source),
            _ => {}
        }
        fs::create_dir_all(&self.root)
    }

    /// A device as the kernel registers it, without its uevent.
    ///
    /// # Errors
    ///
    /// When its files can't be written.
    pub fn create(&self, name: &str, kind: &str, brightness: u32, max: u32) -> io::Result<()> {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir)?;
        for (file, content) in [
            ("type", kind.to_owned()),
            ("max_brightness", max.to_string()),
            ("brightness", brightness.to_string()),
        ] {
            // an LED has no interface type
            if file != "type" || self.subsystem == "backlight" {
                fs::write(dir.join(file), format!("{content}\n"))?;
            }
        }
        Ok(())
    }

    /// The LED's `brightness_hw_changed` as a pipe, which a poll can wait on as it can on the
    /// kernel's file (a regular file refuses it): [`hw_change`](Self::hw_change) writes to it.
    ///
    /// # Errors
    ///
    /// When the pipe can't be made.
    pub fn create_hw_changed(&self, name: &str) -> io::Result<()> {
        let path = self.root.join(name).join("brightness_hw_changed");
        Ok(mknodat(
            CWD,
            path,
            FileType::Fifo,
            Mode::from_raw_mode(0o644),
            0,
        )?)
    }

    /// What firmware does: the LED's `brightness` changes and its `brightness_hw_changed`, the pipe
    /// of [`create_hw_changed`](Self::create_hw_changed), is written. Nothing is sent as a uevent.
    ///
    /// # Errors
    ///
    /// When the file can't be written or there's no pipe.
    pub fn hw_change(&self, name: &str, brightness: u32) -> io::Result<()> {
        self.write(name, brightness)?;
        let pipe = self.root.join(name).join("brightness_hw_changed");
        OpenOptions::new()
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
            .open(pipe)?
            .write_all(b"1\n")
    }

    /// [`create`](Self::create) and the `add` uevent.
    ///
    /// # Errors
    ///
    /// When the files can't be written or the uevent can't be sent.
    pub fn add(&self, name: &str, kind: &str, brightness: u32, max: u32) -> io::Result<()> {
        self.create(name, kind, brightness, max)?;
        self.uevent("add", name, self.subsystem)
    }

    /// Writes the brightness file without a uevent: what a driver does that doesn't tell the
    /// class.
    ///
    /// # Errors
    ///
    /// When the file can't be written.
    pub fn write(&self, name: &str, brightness: u32) -> io::Result<()> {
        fs::write(
            self.root.join(name).join("brightness"),
            format!("{brightness}\n"),
        )
    }

    /// [`write`](Self::write) and the `change` uevent, as a write through sysfs does; the leds class
    /// sends none.
    ///
    /// # Errors
    ///
    /// When the file can't be written or the uevent can't be sent.
    pub fn set(&self, name: &str, brightness: u32) -> io::Result<()> {
        self.write(name, brightness)?;
        if self.subsystem == "backlight" {
            self.uevent("change", name, self.subsystem)?;
        }
        Ok(())
    }

    /// Removes the device and sends the `remove` uevent.
    ///
    /// # Errors
    ///
    /// When the directory can't be removed or the uevent can't be sent.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        fs::remove_dir_all(self.root.join(name))?;
        self.uevent("remove", name, self.subsystem)
    }

    /// Sends a uevent about device `name` of `subsystem`.
    ///
    /// # Errors
    ///
    /// When nothing listens at the socket.
    pub fn uevent(&self, action: &str, name: &str, subsystem: &str) -> io::Result<()> {
        let devpath = format!("/devices/virtual/{subsystem}/{name}");
        let uevent = format!(
            "{action}@{devpath}\0ACTION={action}\0DEVPATH={devpath}\0SUBSYSTEM={subsystem}\0SEQNUM=1\0"
        );
        self.kernel.send_to(uevent.as_bytes(), &self.uevents)?;
        Ok(())
    }
}

/// Creates the directory with the scenario's devices, replacing what an earlier run left.
pub(crate) fn start(session: &Path, scenario: &Scenario, registry: &Registry) -> Result<(), Error> {
    let root = directory(session);
    let write = |source| Error::Write {
        path: root.clone(),
        source,
    };
    let sysfs = Sysfs::at(root.clone(), uevent_socket(session)).map_err(write)?;
    sysfs.reset().map_err(write)?;
    for device in &scenario.device {
        let brightness = device.brightness.min(device.max);
        sysfs
            .create(&device.name, &device.kind, brightness, device.max)
            .map_err(write)?;
    }
    let leds_root = leds_directory(session);
    let leds_write = |source| Error::Write {
        path: leds_root.clone(),
        source,
    };
    let leds = Sysfs::leds(leds_root.clone(), uevent_socket(session)).map_err(leds_write)?;
    leds.reset().map_err(leds_write)?;
    for keyboard in &scenario.keyboard {
        leds.create(
            &keyboard.name,
            "",
            keyboard.brightness.min(keyboard.max),
            keyboard.max,
        )
        .map_err(leds_write)?;
    }
    info!(devices = scenario.device.len(), keyboards = scenario.keyboard.len(), root = %root.display(), "backlight directory ready");
    // what the shell reads are files, so there are no calls to record or fail; a reset writes the
    // scenario's brightness back, as a hotkey daemon would, without a uevent: no test is running
    let at_start: Vec<(String, u32)> = scenario
        .device
        .iter()
        .map(|device| (device.name.clone(), device.brightness.min(device.max)))
        .collect();
    let keyboards_at_start: Vec<(String, u32)> = scenario
        .keyboard
        .iter()
        .map(|keyboard| (keyboard.name.clone(), keyboard.brightness.min(keyboard.max)))
        .collect();
    let (reset_sysfs, session) = (sysfs, session.to_owned());
    let part = Plain::new("backlight", Arc::new(Tape::default()), move || {
        for (name, brightness) in &at_start {
            if let Err(error) = reset_sysfs.write(name, *brightness) {
                warn!(name, %error, "backlight: the brightness was not put back");
            }
        }
        for (name, brightness) in &keyboards_at_start {
            if let Err(error) = leds.write(name, *brightness) {
                warn!(name, %error, "backlight: the keyboard's brightness was not put back");
            }
        }
        std::future::ready(())
    });
    registry.register(
        Fake::new("backlight", vec![part]).with_sync(move |op, args| {
            if op == "set" {
                set(&session, args)
            } else {
                Err(String::new())
            }
        }),
    );
    Ok(())
}

/// `headless-fakes backlight set NAME VALUE`: writes the device's `brightness`, as a hotkey
/// daemon or `brightnessctl` does, and sends the uevent. Without a shell listening the file is
/// still written.
fn set(session: &Path, words: &[String]) -> Result<String, String> {
    let [name, value] = words else {
        return Err("usage: backlight set NAME VALUE".to_owned());
    };
    let dir = directory(session).join(name);
    let max = fs::read_to_string(dir.join("max_brightness"))
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
        .ok_or_else(|| format!("no backlight device {name}: is it in the scenario?"))?;
    let value: u32 = value
        .parse()
        .map_err(|_invalid| format!("{value} is not a brightness"))?;
    if value > max {
        return Err(format!("{value} is above {name}'s maximum, {max}"));
    }
    let write = |error: io::Error| format!("writing {}: {error}", dir.join("brightness").display());
    let sysfs = Sysfs::at(directory(session), uevent_socket(session)).map_err(write)?;
    sysfs.write(name, value).map_err(write)?;
    // nobody listens while no shell with a backlight service runs
    if let Err(error) = sysfs.uevent("change", name, "backlight") {
        info!(%error, "no shell is listening for uevents");
    }
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario() -> Scenario {
        toml::from_str(
            "[[device]]\nname = \"panel\"\nmax = 400\nbrightness = 200\n\n\
             [[device]]\nname = \"acpi\"\nkind = \"firmware\"\nmax = 7\nbrightness = 9\n",
        )
        .unwrap()
    }

    #[test]
    fn the_scenarios_devices_are_files_and_a_set_changes_one_and_says_so() {
        let session = tempfile::tempdir().unwrap();
        fs::create_dir(session.path().join("runtime")).unwrap();
        start(session.path(), &scenario(), &Registry::default()).unwrap();
        let dir = directory(session.path());
        let read =
            |device: &str, file: &str| fs::read_to_string(dir.join(device).join(file)).unwrap();
        assert_eq!(read("panel", "type"), "raw\n");
        assert_eq!(read("panel", "max_brightness"), "400\n");
        assert_eq!(read("panel", "brightness"), "200\n");
        assert_eq!(read("acpi", "type"), "firmware\n");
        assert_eq!(read("acpi", "brightness"), "7\n", "never above its maximum");

        let kernel = UnixDatagram::bind(uevent_socket(session.path())).unwrap();
        let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        set(session.path(), &words("panel 300")).unwrap();
        assert_eq!(read("panel", "brightness"), "300\n");
        let mut buffer = [0; 512];
        let length = kernel.recv(&mut buffer).unwrap();
        let received = &buffer[..length];
        assert!(received.starts_with(b"change@/devices/virtual/backlight/panel\0"));
        assert!(
            received
                .windows(19)
                .any(|field| field == b"SUBSYSTEM=backlight")
        );

        assert!(set(session.path(), &words("panel 401")).is_err());
        assert!(set(session.path(), &words("missing 1")).is_err());
        assert_eq!(read("panel", "brightness"), "300\n");
    }
}
