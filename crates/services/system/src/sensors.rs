//! Temperature sensors from the hwmon class in sysfs: found once, selected by the selectors the
//! windows ask with, and read from only the files behind that selection.
//!
//! # Notes
//!
//! - **Selectors:** `cpu` (the CPU's package sensor, found automatically: the first of
//!   `coretemp`'s `Package id 0`, `k10temp`'s or `zenpower`'s `Tdie`, then `Tctl` (`Tdie` leaves
//!   out the offset some Zen CPUs add for their fans), and `cpu_thermal` for ARM boards),
//!   `device/label` (one sensor of a hwmon device, such as `dell_ddv/CPU`), `device` (all of its
//!   sensors) and `*` (every sensor). One that matches nothing is skipped and logged at debug once
//!   per discovery. A [`SensorReading`] is one matched sensor and selector, in the selectors'
//!   (sorted) order and then by device and sensor number; `critical` is the sensor's `tempN_crit`,
//!   read once at selection, none when absent or not above 0.
//! - **Discovery:** the devices, names and labels are found once ([`Hwmon::discover`], which
//!   also selects) when the set of selectors changes, and again when a selected file has gone
//!   (the hwmon numbers may have changed). A device that appears later shows from the next change
//!   of selectors. Only the selected sensors' `tempN_input` files are opened, since some drivers
//!   answer from the embedded controller or through an SMI that stalls every core, 20 to 50 ms for
//!   a device. A device whose `device/power/runtime_status` is `suspended` is skipped: reading a
//!   runtime-suspended discrete GPU's sensor can wake it.
//! - **Slow sensors:** a device is judged by the total time of all its selected `tempN_input`
//!   files in one pass (the hwmon directory identifies it, not `name`: two `nvme` drives are two
//!   devices). More than 5 ms (`SLOW_READ`) makes it slow: plain hwmon files take 40 µs,
//!   `dell_ddv`'s WMI call 45 to 55 ms with all channels sharing one driver cache (the first
//!   uncached read of a pass pays, the rest are fast), `dell_smm`'s SMI 1.8 ms of CPU for each of
//!   eight channels. A slow device is read, all its channels together in one pass, only every 15 s
//!   (`SLOW_EVERY`) rounded up to a multiple of the sensors' interval, on a tick that happens
//!   anyway; the passes between publish its last values, and the next read judges it again (a
//!   total under 5 ms makes it a fast device), logged at debug when its speed class changes. A
//!   file that several selectors match is read once per pass. A changed set of selectors finds
//!   the sensors again but carries the devices' speed and rhythm and the files' last values
//!   ([`Selection::inherit`]); a slow device with files nobody read before is read whole in that
//!   pass, which blocks it for its read time, and then goes back to its rhythm.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::Instant;
use tracing::debug;

use crate::state::SensorReading;

/// The CPU package sensors known, the first found wins: Intel's package, AMD's die temperature
/// (`Tdie`, which leaves out the offset some Zen CPUs add to `Tctl` for their fans), AMD's control
/// temperature, and the system-on-chip sensor of ARM boards such as the Raspberry Pi.
const CPU_SENSORS: [(&str, Option<&str>); 6] = [
    ("coretemp", Some("Package id 0")),
    ("k10temp", Some("Tdie")),
    ("zenpower", Some("Tdie")),
    ("k10temp", Some("Tctl")),
    ("zenpower", Some("Tctl")),
    ("cpu_thermal", None),
];

/// A pass over a device's files that takes longer than this marks the device slow. Plain hwmon
/// files answer in tens of microseconds; drivers that ask the hardware (`dell_ddv` through WMI:
/// 50 ms, `dell_smm` through an SMI: 2 ms a file, eight files) take several times this and more,
/// kernel time included. The device is judged as a whole: its files may share a cache, so only
/// the first read of a pass pays.
const SLOW_READ: Duration = Duration::from_millis(5);
/// How seldom a slow device is read at most: temperatures move slowly, and every read of it costs
/// more than a whole usage sample. The real interval is the next multiple of the usage interval,
/// so a slow device is read on a tick that happens anyway.
const SLOW_EVERY: Duration = Duration::from_secs(15);

/// The hwmon devices of a class directory (`/sys/class/hwmon`), found once: the devices' names
/// and the sensors' labels are static, so a read costs only the files it needs. Some drivers ask
/// their hardware on every read (the embedded controller, an SMI that stalls every core), so
/// [`Selection::read`] opens nothing but the selected sensors' files.
#[derive(Debug)]
pub(crate) struct Hwmon {
    devices: Vec<Device>,
}

#[derive(Debug)]
struct Device {
    dir: PathBuf,
    name: String,
    runtime_status: PathBuf,
    inputs: Vec<Input>,
}

#[derive(Debug)]
struct Input {
    path: PathBuf,
    critical: PathBuf,
    label: String,
}

/// What a selector string asks for.
enum Selector<'a> {
    Cpu,
    All,
    Device(&'a str),
    Sensor(&'a str, &'a str),
}

impl<'a> Selector<'a> {
    fn parse(text: &'a str) -> Self {
        match text {
            "cpu" => Self::Cpu,
            "*" => Self::All,
            _ => text
                .split_once('/')
                .map_or(Self::Device(text), |(device, label)| {
                    Self::Sensor(device, label)
                }),
        }
    }

    /// Whether the selector names `input` of `device`; `cpu` is what [`Hwmon::cpu`] found.
    fn takes(&self, device: &Device, input: &Input, cpu: Option<(&Device, &Input)>) -> bool {
        match self {
            Self::Cpu => cpu.is_some_and(|(cpu_device, cpu_input)| {
                std::ptr::eq(cpu_device, device) && std::ptr::eq(cpu_input, input)
            }),
            Self::All => true,
            Self::Device(name) => device.name == *name,
            Self::Sensor(name, label) => device.name == *name && input.label == *label,
        }
    }
}

/// The sensors some selectors name, ready to read.
#[derive(Debug)]
pub(crate) struct Selection {
    picked: Vec<Picked>,
    /// The devices behind `files`, one per hwmon directory: two devices with one name are two.
    devices: Vec<Watched>,
    /// The files behind `picked`, one per path however many selectors matched it: a file is read
    /// once per pass.
    files: Vec<File>,
}

/// One hwmon device and what's known of its speed. A device is judged by the time all its
/// selected files took in one pass.
#[derive(Debug)]
struct Watched {
    dir: PathBuf,
    name: String,
    runtime_status: PathBuf,
    /// The last pass took longer than [`SLOW_READ`]: all its files are read together, only every
    /// [`SLOW_EVERY`].
    slow: bool,
    /// Passes since the last read of this device.
    skipped: u32,
}

/// One `tempN_input` file and its last value.
#[derive(Debug)]
struct File {
    path: PathBuf,
    /// Index into [`Selection::devices`].
    device: usize,
    /// Read at least once, even if it failed: a device with files never read is read whole.
    read: bool,
    /// The last value read, in °C; what a pass without a read publishes.
    value: Option<f64>,
}

/// The sensors of one device that one selector matched.
#[derive(Debug)]
struct Picked {
    selector: String,
    device: String,
    inputs: Vec<Pick>,
}

#[derive(Debug)]
struct Pick {
    /// Index into [`Selection::files`].
    file: usize,
    label: String,
    critical: Option<f64>,
}

/// What one pass over a [`Selection`] found.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Readings {
    pub(crate) sensors: Vec<SensorReading>,
    /// A selected file is gone: the hwmon numbers may have changed, so the devices need finding
    /// again.
    pub(crate) stale: bool,
}

impl Hwmon {
    /// Walks the class directory `hwmon`, by device number and sensor number. Reads names and
    /// labels, never a value.
    pub(crate) fn discover(hwmon: &Path) -> Self {
        let mut devices = Vec::new();
        for (_, device) in numbered(hwmon, "hwmon", "") {
            let Ok(name) = fs::read_to_string(device.join("name")) else {
                continue;
            };
            let inputs = numbered(&device, "temp", "_input")
                .into_iter()
                .map(|(number, path)| Input {
                    path,
                    critical: device.join(format!("temp{number}_crit")),
                    label: fs::read_to_string(device.join(format!("temp{number}_label")))
                        .map_or_else(
                            |_unlabelled| format!("temp{number}"),
                            |label| label.trim().to_owned(),
                        ),
                })
                .collect();
            devices.push(Device {
                name: name.trim().to_owned(),
                runtime_status: device.join("device/power/runtime_status"),
                dir: device,
                inputs,
            });
        }
        Self { devices }
    }

    /// The sensors `selectors` name, in the order of the selectors and then of the devices and
    /// sensors; a selector that matches nothing is skipped. Reads the matched sensors' critical
    /// temperatures, which don't change.
    pub(crate) fn select<'a>(&self, selectors: impl IntoIterator<Item = &'a String>) -> Selection {
        let mut picked = Vec::new();
        let mut watched = Vec::new();
        let mut files = Vec::new();
        for selector in selectors {
            let before = picked.len();
            let parsed = Selector::parse(selector);
            let cpu = matches!(parsed, Selector::Cpu)
                .then(|| self.cpu())
                .flatten();
            for device in &self.devices {
                let inputs = device
                    .inputs
                    .iter()
                    .filter(|input| parsed.takes(device, input, cpu))
                    .collect();
                picked.extend(pick(&mut watched, &mut files, selector, device, inputs));
            }
            if picked.len() == before {
                debug!(selector, "matches no sensor");
            }
        }
        Selection {
            picked,
            devices: watched,
            files,
        }
    }

    /// The CPU's sensor: the first known package sensor.
    fn cpu(&self) -> Option<(&Device, &Input)> {
        CPU_SENSORS.iter().find_map(|&(name, label)| {
            self.devices
                .iter()
                .filter(|device| device.name == name)
                .find_map(|device| {
                    let input = device
                        .inputs
                        .iter()
                        .find(|input| label.is_none_or(|label| input.label == label))?;
                    Some((device, input))
                })
        })
    }
}

fn pick(
    watched: &mut Vec<Watched>,
    files: &mut Vec<File>,
    selector: &str,
    device: &Device,
    inputs: Vec<&Input>,
) -> Option<Picked> {
    if inputs.is_empty() {
        return None;
    }
    let device_index = watched_index(watched, device);
    Some(Picked {
        selector: selector.to_owned(),
        device: device.name.clone(),
        inputs: inputs
            .into_iter()
            .map(|input| Pick {
                file: file_index(files, device_index, input),
                label: input.label.clone(),
                critical: match read_input(&input.critical) {
                    Read::Celsius(celsius) if celsius > 0.0 => Some(celsius),
                    _ => None,
                },
            })
            .collect(),
    })
}

fn watched_index(watched: &mut Vec<Watched>, device: &Device) -> usize {
    if let Some(index) = watched.iter().position(|known| known.dir == device.dir) {
        return index;
    }
    watched.push(Watched {
        dir: device.dir.clone(),
        name: device.name.clone(),
        runtime_status: device.runtime_status.clone(),
        slow: false,
        skipped: 0,
    });
    watched.len() - 1
}

fn file_index(files: &mut Vec<File>, device: usize, input: &Input) -> usize {
    if let Some(index) = files.iter().position(|file| file.path == input.path) {
        return index;
    }
    files.push(File {
        path: input.path.clone(),
        device,
        read: false,
        value: None,
    });
    files.len() - 1
}

impl Selection {
    /// Takes over what `earlier` learned about the devices and files both select: which devices
    /// are slow and when they were read, and the files' last values, so that a changed selection
    /// doesn't read a slow device again at once.
    pub(crate) fn inherit(&mut self, earlier: &Self) {
        for device in &mut self.devices {
            if let Some(known) = earlier.devices.iter().find(|known| known.dir == device.dir) {
                device.slow = known.slow;
                device.skipped = known.skipped;
            }
        }
        for file in &mut self.files {
            if let Some(known) = earlier.files.iter().find(|known| known.path == file.path) {
                file.read = known.read;
                file.value = known.value;
            }
        }
    }

    /// Reads the selected sensors in a pass that comes every `interval`.
    ///
    /// A device is slow when its files together took longer than [`SLOW_READ`] in the last pass
    /// that read it. A slow device is read, all its files at once, only every [`SLOW_EVERY`],
    /// rounded up to a multiple of `interval`, and the passes between publish their last values;
    /// each read judges it again. A device with a file never read yet is read whole at once. A
    /// device whose runtime power management has suspended it is skipped: reading
    /// it could wake it, as with a discrete GPU. A sensor that can't be read (a disconnected
    /// probe answers `ENODATA`) is left out.
    pub(crate) fn read(&mut self, interval: Duration) -> Readings {
        self.read_timed(interval, &mut |path| {
            // the tokio clock: a read takes no time on a paused one
            let start = Instant::now();
            let read = read_input(path);
            (read, start.elapsed())
        })
    }

    /// [`Self::read`] with the clock and the file reads in `measure`, which returns the read and
    /// how long it took.
    fn read_timed(
        &mut self,
        interval: Duration,
        measure: &mut impl FnMut(&Path) -> (Read, Duration),
    ) -> Readings {
        let every = u32::try_from(
            SLOW_EVERY
                .as_millis()
                .div_ceil(interval.as_millis().max(1))
                .max(1),
        )
        .unwrap_or(u32::MAX);
        let mut readings = Readings::default();
        for (index, device) in self.devices.iter_mut().enumerate() {
            let mut files: Vec<&mut File> = self
                .files
                .iter_mut()
                .filter(|file| file.device == index)
                .collect();
            if suspended(&device.name, &device.runtime_status) {
                for file in files {
                    file.value = None;
                }
                device.skipped = u32::MAX;
                continue;
            }
            let unread = files.iter().any(|file| !file.read);
            if device.slow && !unread && device.skipped.saturating_add(1) < every {
                device.skipped = device.skipped.saturating_add(1);
                continue;
            }
            device.skipped = 0;
            let mut took = Duration::ZERO;
            for file in &mut files {
                let (read, file_took) = measure(&file.path);
                took += file_took;
                file.read = true;
                file.value = match read {
                    Read::Celsius(celsius) => Some(celsius),
                    Read::Gone => {
                        readings.stale = true;
                        None
                    }
                    Read::Unreadable => None,
                };
            }
            let slow = took > SLOW_READ;
            if slow != device.slow {
                debug!(
                    device = device.name,
                    took_ms = took.as_millis(),
                    slow,
                    "sensor speed changed"
                );
                device.slow = slow;
            }
        }
        for picked in &self.picked {
            for input in &picked.inputs {
                let Some(value) = self.files.get(input.file).and_then(|file| file.value) else {
                    continue;
                };
                readings.sensors.push(SensorReading {
                    selector: picked.selector.clone(),
                    device: picked.device.clone(),
                    label: input.label.clone(),
                    value,
                    critical: input.critical,
                });
            }
        }
        readings
    }
}

fn suspended(device: &str, runtime_status: &Path) -> bool {
    let suspended =
        fs::read_to_string(runtime_status).is_ok_and(|status| status.trim() == "suspended");
    if suspended {
        debug!(device, "suspended, its temperatures left out");
    }
    suspended
}

enum Read {
    Celsius(f64),
    Gone,
    Unreadable,
}

fn read_input(path: &Path) -> Read {
    match fs::read_to_string(path) {
        Ok(text) => millidegrees(&text).map_or(Read::Unreadable, Read::Celsius),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Read::Gone,
        Err(_) => Read::Unreadable,
    }
}

/// The entries of `dir` named `{prefix}N{suffix}`, by `N`.
fn numbered(dir: &Path, prefix: &str, suffix: &str) -> Vec<(u32, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut numbered: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name
                .to_str()?
                .strip_prefix(prefix)?
                .strip_suffix(suffix)?
                .parse()
                .ok()?;
            Some((number, entry.path()))
        })
        .collect();
    numbered.sort_by_key(|&(number, _)| number);
    numbered
}

/// A `tempN_input` value: millidegrees Celsius.
fn millidegrees(text: &str) -> Option<f64> {
    let value: i32 = text.trim().parse().ok()?;
    Some(f64::from(value) / 1000.0)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;

    const USAGE: Duration = Duration::from_secs(3);

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A hwmon device: its number, its name, and its sensors' numbers, labels, and millidegrees.
    type Device<'a> = (u32, &'a str, &'a [(u32, Option<&'a str>, &'a str)]);

    fn hwmon(devices: &[Device<'_>]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (number, name, sensors) in devices {
            let device = dir.path().join(format!("hwmon{number}"));
            write(device.join("name"), &format!("{name}\n"));
            for (sensor, label, value) in *sensors {
                write(device.join(format!("temp{sensor}_input")), value);
                if let Some(label) = label {
                    write(
                        device.join(format!("temp{sensor}_label")),
                        &format!("{label}\n"),
                    );
                }
            }
        }
        dir
    }

    fn reading(selector: &str, device: &str, label: &str, celsius: f64) -> SensorReading {
        SensorReading {
            selector: selector.into(),
            device: device.into(),
            label: label.into(),
            value: celsius,
            critical: None,
        }
    }

    fn read(hwmon: &Path, selectors: &[&str]) -> Vec<SensorReading> {
        let selectors: Vec<String> = selectors.iter().map(|&selector| selector.into()).collect();
        Hwmon::discover(hwmon)
            .select(&selectors)
            .read(USAGE)
            .sensors
    }

    fn laptop() -> TempDir {
        hwmon(&[
            (10, "nvme", &[(1, Some("Composite"), "38850\n")]),
            (
                2,
                "coretemp",
                &[
                    (10, Some("Core 8"), "51000\n"),
                    (1, Some("Package id 0"), "55000\n"),
                    (2, Some("Core 0"), "49000\n"),
                ],
            ),
            (3, "acpitz", &[(1, None, "-5000\n")]),
        ])
    }

    #[test]
    fn a_selector_picks_the_cpu_a_device_a_sensor_or_everything() {
        let dir = laptop();
        let path = dir.path();
        assert_eq!(
            read(path, &["cpu"]),
            [reading("cpu", "coretemp", "Package id 0", 55.0)]
        );
        assert_eq!(
            read(path, &["coretemp"]),
            [
                reading("coretemp", "coretemp", "Package id 0", 55.0),
                reading("coretemp", "coretemp", "Core 0", 49.0),
                reading("coretemp", "coretemp", "Core 8", 51.0),
            ]
        );
        assert_eq!(
            read(path, &["coretemp/Core 8"]),
            [reading("coretemp/Core 8", "coretemp", "Core 8", 51.0)]
        );
        assert_eq!(
            read(path, &["*"]),
            [
                reading("*", "coretemp", "Package id 0", 55.0),
                reading("*", "coretemp", "Core 0", 49.0),
                reading("*", "coretemp", "Core 8", 51.0),
                reading("*", "acpitz", "temp1", -5.0),
                reading("*", "nvme", "Composite", 38.85),
            ]
        );
    }

    #[test]
    fn rows_come_in_the_selectors_order_and_unknown_selectors_match_nothing() {
        let dir = laptop();
        assert_eq!(
            read(dir.path(), &["nvme", "missing", "acpitz/Fan", "cpu"]),
            [
                reading("nvme", "nvme", "Composite", 38.85),
                reading("cpu", "coretemp", "Package id 0", 55.0),
            ]
        );
        assert_eq!(read(dir.path(), &[]), []);
    }

    #[test]
    fn amd_cpus_prefer_tdie_to_tctl() {
        let cpu = |dir: &TempDir| read(dir.path(), &["cpu"]).first().map(|row| row.value);
        let both = hwmon(&[(
            0,
            "k10temp",
            &[(1, Some("Tctl"), "70000"), (2, Some("Tdie"), "60000")],
        )]);
        assert_eq!(cpu(&both), Some(60.0));
        let tctl = hwmon(&[(0, "k10temp", &[(1, Some("Tctl"), "45125")])]);
        assert_eq!(cpu(&tctl), Some(45.125));
        let unknown = hwmon(&[(0, "acpitz", &[(1, None, "45000")])]);
        assert_eq!(cpu(&unknown), None);
    }

    #[test]
    fn a_device_and_label_select_one_sensor_of_a_vendor_device() {
        let dir = hwmon(&[
            (0, "coretemp", &[(1, Some("Package id 0"), "55000")]),
            (
                1,
                "thinkpad",
                &[(1, Some("CPU"), "57000"), (2, Some("GPU"), "48000")],
            ),
        ]);
        assert_eq!(
            read(dir.path(), &["thinkpad/GPU"]),
            [reading("thinkpad/GPU", "thinkpad", "GPU", 48.0)]
        );
    }

    #[test]
    fn the_critical_temperature_is_read_when_the_device_says() {
        let dir = laptop();
        write(dir.path().join("hwmon2/temp1_crit"), "100000\n");
        write(dir.path().join("hwmon3/temp1_crit"), "0\n");
        let rows = read(dir.path(), &["cpu", "acpitz", "nvme"]);
        let critical: Vec<_> = rows.iter().map(|row| row.critical).collect();
        assert_eq!(critical, [Some(100.0), None, None]);
    }

    #[test]
    fn suspended_devices_and_unreadable_sensors_are_left_out() {
        let dir = hwmon(&[
            (0, "amdgpu", &[(1, Some("edge"), "60000")]),
            (
                1,
                "nvme",
                &[(1, Some("Composite"), "40000"), (2, Some("Sensor 1"), "")],
            ),
            (2, "broken", &[(1, None, "not a number")]),
        ]);
        write(
            dir.path().join("hwmon0/device/power/runtime_status"),
            "suspended\n",
        );
        write(
            dir.path().join("hwmon1/device/power/runtime_status"),
            "active\n",
        );
        assert_eq!(
            read(dir.path(), &["*"]),
            [reading("*", "nvme", "Composite", 40.0)]
        );
    }

    #[test]
    fn a_missing_class_directory_has_no_sensors() {
        let dir = TempDir::new().unwrap();
        let sensors = Hwmon::discover(&dir.path().join("missing"));
        let selectors = ["cpu".to_owned(), "*".to_owned()];
        assert_eq!(sensors.select(&selectors).read(USAGE), Readings::default());
    }

    #[test]
    fn only_the_selected_files_are_read_after_discovery_and_a_gone_file_is_stale() {
        let dir = hwmon(&[
            (0, "dell_ddv", &[(1, Some("Battery"), "30000")]),
            (1, "coretemp", &[(1, Some("Package id 0"), "55000")]),
        ]);
        let sensors = Hwmon::discover(dir.path());
        let mut selection = sensors.select(&["cpu".to_owned()]);
        fs::remove_file(dir.path().join("hwmon0/temp1_input")).unwrap();
        write(dir.path().join("hwmon1/temp1_input"), "56000");
        write(dir.path().join("hwmon1/temp1_label"), "Core 0\n");
        let readings = selection.read(USAGE);
        assert_eq!(
            readings.sensors,
            [reading("cpu", "coretemp", "Package id 0", 56.0)],
            "labels are static"
        );
        assert!(!readings.stale);

        fs::remove_file(dir.path().join("hwmon1/temp1_input")).unwrap();
        let readings = selection.read(USAGE);
        assert_eq!((readings.sensors.len(), readings.stale), (0, true));
    }

    /// A fake clock: every file takes the time `took` names for its file name, and counts reads.
    struct Clock<'a> {
        took: &'a dyn Fn(&str) -> Duration,
        reads: Vec<String>,
    }

    impl Clock<'_> {
        fn measure(&mut self, path: &Path) -> (Read, Duration) {
            let name = path
                .parent()
                .and_then(Path::file_name)
                .unwrap()
                .to_string_lossy();
            self.reads.push(name.to_string());
            (read_input(path), (self.took)(&name))
        }
    }

    fn slow_ddv(name: &str) -> Duration {
        if name == "hwmon0" {
            Duration::from_millis(50)
        } else {
            Duration::from_micros(40)
        }
    }

    fn slow_and_fast() -> TempDir {
        hwmon(&[
            (0, "dell_ddv", &[(1, Some("CPU"), "40000")]),
            (1, "coretemp", &[(1, Some("Package id 0"), "55000")]),
        ])
    }

    fn pass(selection: &mut Selection, interval: Duration, clock: &mut Clock<'_>) -> Readings {
        selection.read_timed(interval, &mut |path| clock.measure(path))
    }

    #[test]
    fn a_slow_sensor_is_read_every_few_passes_and_keeps_its_value_between() {
        let dir = slow_and_fast();
        let mut selection = Hwmon::discover(dir.path()).select(&["*".to_owned()]);
        let mut clock = Clock {
            took: &slow_ddv,
            reads: Vec::new(),
        };

        let first = pass(&mut selection, USAGE, &mut clock);
        assert_eq!(first.sensors.len(), 2);
        assert_eq!(
            clock.reads,
            ["hwmon0", "hwmon1"],
            "every file is read once at first"
        );

        write(dir.path().join("hwmon0/temp1_input"), "41000");
        write(dir.path().join("hwmon1/temp1_input"), "56000");
        clock.reads.clear();
        // 15 s over a 3 s interval: read on the fifth pass after a read
        for _ in 0..4 {
            let readings = pass(&mut selection, USAGE, &mut clock);
            let values: Vec<_> = readings.sensors.iter().map(|row| row.value).collect();
            assert_eq!(values[0], 40.0, "the slow sensor keeps its value");
            assert_eq!(values[1], 56.0, "the fast one is read every pass");
        }
        assert_eq!(clock.reads, ["hwmon1"; 4]);
        let readings = pass(&mut selection, USAGE, &mut clock);
        assert_eq!(readings.sensors.first().map(|row| row.value), Some(41.0));
        assert_eq!(
            clock.reads.iter().filter(|name| *name == "hwmon0").count(),
            1
        );
    }

    #[test]
    fn the_slow_interval_is_a_multiple_of_the_usage_interval() {
        for (interval, passes) in [(250, 60), (4000, 4), (7000, 3), (20_000, 1), (3000, 5)] {
            let dir = slow_and_fast();
            let mut selection = Hwmon::discover(dir.path()).select(&["dell_ddv".to_owned()]);
            let mut clock = Clock {
                took: &slow_ddv,
                reads: Vec::new(),
            };
            let interval = Duration::from_millis(interval);
            pass(&mut selection, interval, &mut clock);
            clock.reads.clear();
            let mut until_read = 0;
            while clock.reads.is_empty() {
                pass(&mut selection, interval, &mut clock);
                until_read += 1;
            }
            assert_eq!(until_read, passes, "at {interval:?}");
            assert!(interval * until_read >= SLOW_EVERY);
        }
    }

    #[test]
    fn a_sensor_that_got_fast_is_read_every_pass_again() {
        let dir = slow_and_fast();
        let mut selection = Hwmon::discover(dir.path()).select(&["dell_ddv".to_owned()]);
        let mut clock = Clock {
            took: &slow_ddv,
            reads: Vec::new(),
        };
        pass(&mut selection, USAGE, &mut clock);
        let fast = |_: &str| Duration::from_micros(40);
        clock.took = &fast;
        for _ in 0..5 {
            pass(&mut selection, USAGE, &mut clock);
        }
        clock.reads.clear();
        pass(&mut selection, USAGE, &mut clock);
        pass(&mut selection, USAGE, &mut clock);
        assert_eq!(clock.reads, ["hwmon0", "hwmon0"]);
    }

    #[test]
    fn a_file_two_selectors_match_is_read_once_per_pass() {
        let dir = slow_and_fast();
        let selectors = [
            "*".to_owned(),
            "dell_ddv".to_owned(),
            "dell_ddv/CPU".to_owned(),
        ];
        let mut selection = Hwmon::discover(dir.path()).select(&selectors);
        let mut clock = Clock {
            took: &slow_ddv,
            reads: Vec::new(),
        };
        let readings = pass(&mut selection, USAGE, &mut clock);
        assert_eq!(readings.sensors.len(), 4);
        assert_eq!(clock.reads, ["hwmon0", "hwmon1"]);
    }

    #[test]
    fn a_new_selection_inherits_what_the_old_one_knew() {
        let dir = slow_and_fast();
        let sensors = Hwmon::discover(dir.path());
        let mut clock = Clock {
            took: &slow_ddv,
            reads: Vec::new(),
        };
        let mut before = sensors.select(&["dell_ddv/CPU".to_owned()]);
        pass(&mut before, USAGE, &mut clock);
        clock.reads.clear();

        let mut after = sensors.select(&["*".to_owned()]);
        after.inherit(&before);
        let readings = pass(&mut after, USAGE, &mut clock);
        assert_eq!(clock.reads, ["hwmon1"], "the slow sensor is not read again");
        assert_eq!(readings.sensors.len(), 2);
        assert_eq!(readings.sensors.first().map(|row| row.value), Some(40.0));
    }

    const CHANNELS: &[(u32, Option<&str>, &str)] = &[
        (1, Some("A"), "40000"),
        (2, Some("B"), "41000"),
        (3, Some("C"), "42000"),
        (4, Some("D"), "43000"),
    ];

    fn count(clock: &Clock<'_>, name: &str) -> usize {
        clock.reads.iter().filter(|read| *read == name).count()
    }

    #[test]
    fn a_device_of_fast_channels_that_are_slow_together_is_read_together_every_few_passes() {
        let dir = hwmon(&[
            (0, "dell_smm", CHANNELS),
            (1, "coretemp", &[(1, Some("Package id 0"), "55000")]),
        ]);
        let mut selection = Hwmon::discover(dir.path()).select(&["*".to_owned()]);
        let two_ms = |name: &str| {
            if name == "hwmon0" {
                Duration::from_millis(2)
            } else {
                Duration::from_micros(40)
            }
        };
        let mut clock = Clock {
            took: &two_ms,
            reads: Vec::new(),
        };
        pass(&mut selection, USAGE, &mut clock);
        assert_eq!(count(&clock, "hwmon0"), 4);
        clock.reads.clear();
        for _ in 0..4 {
            let readings = pass(&mut selection, USAGE, &mut clock);
            assert_eq!(readings.sensors.len(), 5, "the last values stay");
        }
        assert_eq!(
            clock.reads, ["hwmon1"; 4],
            "the fast device is read every pass"
        );
        pass(&mut selection, USAGE, &mut clock);
        assert_eq!(count(&clock, "hwmon0"), 4, "all channels, in one pass");
        assert_eq!(count(&clock, "hwmon1"), 5);
    }

    #[test]
    fn a_device_whose_first_read_is_slow_is_judged_slow_as_a_whole() {
        let dir = hwmon(&[
            (0, "dell_ddv", CHANNELS),
            (1, "coretemp", &[(1, Some("Package id 0"), "55000")]),
        ]);
        let mut selection = Hwmon::discover(dir.path()).select(&["*".to_owned()]);
        let calls = std::cell::Cell::new(0_u32);
        // the driver's cache: the first read of a pass of four is uncached
        let cached = |name: &str| {
            if name != "hwmon0" {
                return Duration::from_micros(40);
            }
            calls.update(|n| n + 1);
            if calls.get() % 4 == 1 {
                Duration::from_millis(47)
            } else {
                Duration::from_micros(40)
            }
        };
        let mut clock = Clock {
            took: &cached,
            reads: Vec::new(),
        };
        for _ in 0..11 {
            pass(&mut selection, USAGE, &mut clock);
        }
        assert_eq!(count(&clock, "hwmon0"), 12, "three passes of four channels");
        assert_eq!(count(&clock, "hwmon1"), 11);
    }

    #[test]
    fn a_new_selection_reads_unread_files_at_once_and_keeps_the_rhythm_of_a_device_it_knows() {
        let dir = hwmon(&[
            (0, "dell_ddv", CHANNELS),
            (1, "coretemp", &[(1, Some("Package id 0"), "55000")]),
        ]);
        let sensors = Hwmon::discover(dir.path());
        let mut clock = Clock {
            took: &slow_ddv,
            reads: Vec::new(),
        };

        let mut bar = sensors.select(&["dell_ddv".to_owned()]);
        pass(&mut bar, USAGE, &mut clock);
        clock.reads.clear();
        let mut dropdown = sensors.select(&["*".to_owned()]);
        dropdown.inherit(&bar);
        let readings = pass(&mut dropdown, USAGE, &mut clock);
        assert_eq!(clock.reads, ["hwmon1"], "the whole device is known");
        assert_eq!(readings.sensors.len(), 5);

        let mut bar = sensors.select(&["dell_ddv/A".to_owned()]);
        pass(&mut bar, USAGE, &mut clock);
        clock.reads.clear();
        let mut dropdown = sensors.select(&["*".to_owned()]);
        dropdown.inherit(&bar);
        pass(&mut dropdown, USAGE, &mut clock);
        assert_eq!(
            count(&clock, "hwmon0"),
            4,
            "the unread channels bring the whole device"
        );
        clock.reads.clear();
        pass(&mut dropdown, USAGE, &mut clock);
        assert_eq!(clock.reads, ["hwmon1"], "then it keeps its rhythm");
    }

    #[test]
    fn two_devices_with_one_name_are_throttled_separately() {
        let dir = hwmon(&[(0, "nvme", &CHANNELS[..2]), (1, "nvme", &CHANNELS[..2])]);
        let mut selection = Hwmon::discover(dir.path()).select(&["nvme".to_owned()]);
        let took = |name: &str| {
            if name == "hwmon0" {
                Duration::from_millis(3)
            } else {
                Duration::from_millis(1)
            }
        };
        let mut clock = Clock {
            took: &took,
            reads: Vec::new(),
        };
        pass(&mut selection, USAGE, &mut clock);
        clock.reads.clear();
        pass(&mut selection, USAGE, &mut clock);
        assert_eq!(clock.reads, ["hwmon1"; 2], "6 ms is slow, 2 ms is not");
    }
}
