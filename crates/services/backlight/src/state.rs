//! The published state, and reading it from the backlight class in sysfs.

use std::fmt;
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::path::Path;

use tracing::{debug, warn};

use crate::Error;

/// A device's kernel name, its directory under `/sys/class/backlight` (`intel_backlight`,
/// `amdgpu_bl0`, `acpi_video0`) or, for a keyboard's, under `/sys/class/leds` (`tpacpi::kbd_backlight`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceName(pub String);

impl fmt::Display for DeviceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One backlight device: a screen's, or a keyboard's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The device's kernel name, which actions address it by.
    pub name: DeviceName,
    /// The brightness, from 0 to [`max`](Self::max). 0 switches some panels off entirely, and is a
    /// keyboard's normal off.
    pub brightness: u32,
    /// The highest brightness. The device's own scale: 7 for some firmware interfaces,
    /// thousands for some GPUs.
    pub max: NonZeroU32,
}

/// The backlight service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BacklightState {
    /// Every screen backlight device, the one to show first.
    ///
    /// The order is the kernel's interface type, as other tools prefer them: `firmware` (ACPI),
    /// then `platform` (vendor drivers), then `raw` (the GPU's own register), then by name. While
    /// the service is available, there's at least one.
    pub devices: Vec<Device>,
    /// Every keyboard backlight, by name; may be empty while the service is available.
    pub keyboards: Vec<Device>,
}

/// The backlight class's interface types, in the order of preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Firmware,
    Platform,
    Raw,
    Unknown,
}

impl Kind {
    fn parse(text: &str) -> Self {
        match text {
            "firmware" => Self::Firmware,
            "platform" => Self::Platform,
            "raw" => Self::Raw,
            _ => Self::Unknown,
        }
    }
}

/// Reads every device in the backlight class directory `root`, in the order
/// [`BacklightState::devices`] has them. A device that can't be read is logged and left out; a
/// missing `root` has no devices.
///
/// The attributes it reads hold the class's cached values: reading them doesn't reach the hardware,
/// so they're read in place rather than on a blocking thread. `actual_brightness`, which asks the
/// driver, isn't read.
///
/// # Errors
///
/// [`Error::List`] when `root` exists but can't be listed.
pub(crate) fn read_devices(root: &Path) -> Result<Vec<Device>, Error> {
    read_class(root, |_name| true, read_device)
}

/// Reads the keyboard backlights in the leds class directory `root`: the LEDs whose name contains
/// `kbd_backlight`, by name. Otherwise as [`read_devices`]; a missing `root` has none.
///
/// # Errors
///
/// [`Error::List`] when `root` exists but can't be listed.
pub(crate) fn read_keyboards(root: &Path) -> Result<Vec<Device>, Error> {
    read_class(root, is_keyboard, read_led)
}

/// Whether the leds class's `name` is a keyboard backlight (`tpacpi::kbd_backlight`,
/// `asus::kbd_backlight`); no other LED (`input3::capslock`) is.
pub(crate) fn is_keyboard(name: &str) -> bool {
    name.contains("kbd_backlight")
}

fn read_class<K: Ord>(
    root: &Path,
    accepts: impl Fn(&str) -> bool,
    read: impl Fn(&Path) -> io::Result<(K, u32, NonZeroU32)>,
) -> Result<Vec<Device>, Error> {
    let list_error = |source| Error::List {
        path: root.to_owned(),
        source,
    };
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(list_error(error)),
    };
    let mut devices = Vec::new();
    for entry in entries {
        let entry = entry.map_err(list_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            warn!(name = ?entry.file_name(), "a backlight device's name isn't UTF-8, skipped it");
            continue;
        };
        if !accepts(&name) {
            continue;
        }
        match read(&entry.path()) {
            Ok((kind, brightness, max)) => devices.push((
                kind,
                Device {
                    name: DeviceName(name),
                    brightness,
                    max,
                },
            )),
            // gone between listing and reading
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                debug!(device = name, %error, "a backlight device vanished");
            }
            Err(error) => warn!(device = name, %error, "skipped a backlight device"),
        }
    }
    devices
        .sort_by(|(a_kind, a), (b_kind, b)| a_kind.cmp(b_kind).then_with(|| a.name.cmp(&b.name)));
    Ok(devices.into_iter().map(|(_, device)| device).collect())
}

fn read_led(dir: &Path) -> io::Result<((), u32, NonZeroU32)> {
    let (brightness, max) = levels(dir)?;
    Ok(((), brightness, max))
}

fn levels(dir: &Path) -> io::Result<(u32, NonZeroU32)> {
    let max = NonZeroU32::new(number(dir, "max_brightness")?)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "max_brightness is 0"))?;
    // the kernel refuses writes above max, so more is a driver's bug
    Ok((number(dir, "brightness")?.min(max.get()), max))
}

fn read_device(dir: &Path) -> io::Result<(Kind, u32, NonZeroU32)> {
    let (brightness, max) = levels(dir)?;
    let kind = Kind::parse(attribute(dir, "type")?.as_str());
    Ok((kind, brightness, max))
}

fn attribute(dir: &Path, name: &str) -> io::Result<String> {
    Ok(fs::read_to_string(dir.join(name))?.trim().to_owned())
}

fn number(dir: &Path, name: &str) -> io::Result<u32> {
    let text = attribute(dir, name)?;
    text.parse().map_err(|_not_a_number| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name} isn't a brightness: {text:?}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use tempfile::TempDir;

    use super::*;

    fn add(root: &Path, name: &str, kind: &str, brightness: &str, max: &str) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("type"), format!("{kind}\n")).unwrap();
        fs::write(dir.join("brightness"), format!("{brightness}\n")).unwrap();
        fs::write(dir.join("max_brightness"), format!("{max}\n")).unwrap();
    }

    fn device(name: &str, brightness: u32, max: u32) -> Device {
        Device {
            name: DeviceName(name.into()),
            brightness,
            max: NonZeroU32::new(max).unwrap(),
        }
    }

    #[test]
    fn a_device_is_read_from_its_attributes() {
        let root = TempDir::new().unwrap();
        add(root.path(), "intel_backlight", "raw", "200", "400");
        assert_eq!(
            read_devices(root.path()).unwrap(),
            [device("intel_backlight", 200, 400)]
        );
    }

    #[test]
    fn devices_are_ordered_firmware_platform_raw_then_by_name() {
        let root = TempDir::new().unwrap();
        add(root.path(), "intel_backlight", "raw", "1", "400");
        add(root.path(), "amdgpu_bl0", "raw", "1", "255");
        add(root.path(), "strange", "something new", "1", "10");
        add(root.path(), "thinkpad_screen", "platform", "1", "15");
        add(root.path(), "acpi_video0", "firmware", "1", "7");
        let names: Vec<String> = read_devices(root.path())
            .unwrap()
            .into_iter()
            .map(|device| device.name.0)
            .collect();
        assert_eq!(
            names,
            [
                "acpi_video0",
                "thinkpad_screen",
                "amdgpu_bl0",
                "intel_backlight",
                "strange"
            ]
        );
    }

    #[test]
    fn a_missing_directory_has_no_devices() {
        let root = TempDir::new().unwrap();
        assert_eq!(read_devices(&root.path().join("backlight")).unwrap(), []);
    }

    #[test]
    fn a_directory_that_cant_be_listed_is_an_error() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("backlight");
        fs::write(&file, "").unwrap();
        assert_matches!(read_devices(&file), Err(Error::List { .. }));
    }

    #[test]
    fn devices_that_cant_be_read_are_left_out() {
        let root = TempDir::new().unwrap();
        add(root.path(), "good", "raw", "3", "10");
        add(root.path(), "garbled", "raw", "bright", "10");
        add(root.path(), "negative", "raw", "-1", "10");
        add(root.path(), "no_levels", "raw", "0", "0");
        fs::create_dir(root.path().join("half_gone")).unwrap();
        assert_eq!(read_devices(root.path()).unwrap(), [device("good", 3, 10)]);
    }

    #[test]
    fn only_kbd_backlight_leds_are_keyboards_and_off_is_a_brightness() {
        let root = TempDir::new().unwrap();
        for (name, brightness, max) in [
            ("tpacpi::kbd_backlight", "0", "2"),
            ("asus::kbd_backlight", "3", "3"),
            ("input3::capslock", "1", "1"),
            ("phy0-led", "0", "1"),
        ] {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("brightness"), format!("{brightness}\n")).unwrap();
            fs::write(dir.join("max_brightness"), format!("{max}\n")).unwrap();
        }
        assert_eq!(
            read_keyboards(root.path()).unwrap(),
            [
                device("asus::kbd_backlight", 3, 3),
                device("tpacpi::kbd_backlight", 0, 2)
            ]
        );
        assert_eq!(read_keyboards(&root.path().join("none")).unwrap(), []);
    }

    #[test]
    fn brightness_above_max_is_max() {
        let root = TempDir::new().unwrap();
        add(root.path(), "buggy", "raw", "500", "400");
        assert_eq!(
            read_devices(root.path()).unwrap(),
            [device("buggy", 400, 400)]
        );
    }
}
