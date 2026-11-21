//! A fake hwmon class directory, standing in for `/sys/class/hwmon`: the session's system service
//! reads the sensors here, never the machine's. A sensor with a `read-ms` is a named pipe that a
//! thread of the fake answers after that long, so a read of it blocks for as long as a driver that
//! asks its hardware (`dell_ddv` through WMI) would, without using CPU.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustix::fs::{CWD, FileType, Mode, mknodat};
use serde::Deserialize;
use tracing::info;

use crate::Error;
use crate::control::{Fake, Plain, Registry};
use crate::faults::Tape;

/// The `[hwmon]` section: the devices the directory starts with.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    #[serde(default)]
    device: Vec<Device>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Device {
    /// The driver's name, which selectors match (`dell_ddv`).
    name: String,
    #[serde(default)]
    sensor: Vec<Sensor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Sensor {
    label: String,
    celsius: f64,
    /// How long a read takes to answer; 0 is a plain file.
    #[serde(default)]
    read_ms: u64,
}

/// The directory standing in for `/sys`; the session exports it as `ATRIA_TEST_SYSTEM_SYSFS`.
fn directory(session: &Path) -> PathBuf {
    session.join("runtime/sys")
}

/// Creates the tree with the scenario's devices, replacing what an earlier run left, and starts
/// the threads that answer the slow sensors.
pub(crate) fn start(session: &Path, scenario: &Scenario, registry: &Registry) -> Result<(), Error> {
    let root = directory(session);
    let write = |path: &Path, source| Error::Write {
        path: path.to_owned(),
        source,
    };
    match fs::remove_dir_all(&root) {
        Err(source) if source.kind() != io::ErrorKind::NotFound => {
            return Err(write(&root, source));
        }
        _ => {}
    }
    for (number, device) in scenario.device.iter().enumerate() {
        let dir = root.join(format!("class/hwmon/hwmon{number}"));
        fs::create_dir_all(&dir).map_err(|source| write(&dir, source))?;
        let name = dir.join("name");
        fs::write(&name, format!("{}\n", device.name)).map_err(|source| write(&name, source))?;
        for (index, sensor) in device.sensor.iter().enumerate() {
            let index = index + 1;
            let label = dir.join(format!("temp{index}_label"));
            fs::write(&label, format!("{}\n", sensor.label))
                .map_err(|source| write(&label, source))?;
            let input = dir.join(format!("temp{index}_input"));
            let value = format!("{}\n", (sensor.celsius * 1000.0).round());
            if sensor.read_ms == 0 {
                fs::write(&input, value).map_err(|source| write(&input, source))?;
            } else {
                mknodat(CWD, &input, FileType::Fifo, Mode::from_raw_mode(0o644), 0)
                    .map_err(|source| write(&input, source.into()))?;
                answer_slowly(input, value, Duration::from_millis(sensor.read_ms));
            }
        }
    }
    info!(devices = scenario.device.len(), root = %root.display(), "hwmon tree ready");
    // static files that no call changes: nothing to record, fail or reset
    let part = Plain::new(
        "hwmon",
        Arc::new(Tape::default()),
        || std::future::ready(()),
    );
    registry.register(Fake::new("hwmon", vec![part]));
    Ok(())
}

/// How long the pipe stays closed after an answer: a reader closes within microseconds of the end.
const REOPEN_GUARD: Duration = Duration::from_millis(20);

/// Serves `value` on the pipe `path` to one reader after another, each after `delay`.
#[expect(
    clippy::disallowed_methods,
    reason = "the fake plays hardware that takes this long to answer"
)]
fn answer_slowly(path: PathBuf, value: String, delay: Duration) {
    std::thread::spawn(move || {
        loop {
            // opening for writing blocks until a reader opens the pipe
            let Ok(mut pipe) = OpenOptions::new().write(true).open(&path) else {
                return;
            };
            std::thread::sleep(delay);
            // a reader that gave up has nobody to hear the value
            let _gone = pipe.write_all(value.as_bytes());
            drop(pipe);
            // a writer that reopens while the reader still has the pipe open feeds it the value
            // again instead of letting it see the end
            std::thread::sleep(REOPEN_GUARD);
        }
    });
}
