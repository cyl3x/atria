//! `headless-fakes`: fake system and session services on the headless test session's private
//! buses, so a shell can be seen and clicked against realistic data without reaching the user's
//! system. A scenario file picks which fakes run and what they start with; commands change their
//! state as the real daemons would.
//!
//! Every fake answers the generic ops of `control.rs` on one control socket: the calls it took,
//! faults on the next calls (`fail`, `delay`), `vanish` and `back` for a daemon that leaves the
//! bus, and `reset` to its scenario's state.
//!
//! The binary only runs inside the session (`headless fakes [SCENARIO]`, docs/testing.md), and
//! only connects to the session's own bus sockets, never to an address from the environment.
//!
//! The crate is also a library: a fake whose module is public is the one a service's tests serve
//! on their own private bus or socket, so a test and the session play the same daemon. A
//! dev-dependency of the service crates only; the modules are for tests.

#![allow(
    missing_docs,
    reason = "fakes for this repository's tests, not a published interface"
)]

pub mod backlight;
mod bluetooth;
mod bus;
mod control;
mod faults;
pub mod greetd;
mod hwmon;
mod image;
pub mod logind;
mod media;
pub mod network;
mod pad;
pub mod polkitd;
pub mod power;
pub mod rfkill;
mod tray;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{env, fs, io};

use serde::Deserialize;
use tracing::info;

/// Set by the headless session for every process it starts, to the session's directory.
const SESSION_MARKER: &str = "ATRIA_TEST_HEADLESS";
/// A laptop at home, used without a scenario file.
const LAPTOP: &str = include_str!("../scenarios/laptop.toml");
/// The scenarios that come with the fakes, by the name an argument may give.
const SCENARIOS: [(&str, &str); 3] = [
    ("greeter", include_str!("../scenarios/greeter.toml")),
    ("laptop", LAPTOP),
    ("slow-sensor", include_str!("../scenarios/slow-sensor.toml")),
];

/// Why the fakes' command line failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "{SESSION_MARKER} is not set: run inside the headless session, as `headless fakes [SCENARIO]`"
    )]
    NotInSession,
    #[error("the session has no bus at {path}: is it running?")]
    NoBus { path: PathBuf },
    #[error(
        "usage: headless-fakes [SCENARIO] | headless-fakes FAKE OP [WORDS]… | headless-fakes FAKE fail MEMBER ERROR MESSAGE [TIMES] | headless-fakes FAKE delay MEMBER MS [TIMES], with FAKE one of {}, or `all reset`",
        FAKES.join(", ")
    )]
    Usage,
    #[error("talking to the {fake} fake at {path}: does the scenario have a [{fake}] section?")]
    Control {
        fake: String,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the {fake} fake refused: {message}")]
    Refused { fake: String, message: String },
    #[error(
        "no scenario file or name {name}: the scenarios are {}",
        scenario_names()
    )]
    NoScenario { name: String },
    #[error("reading {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("parsing {scenario}")]
    Parse {
        scenario: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("the scenario {problem}")]
    Scenario { problem: String },
    #[error("starting the runtime")]
    Runtime {
        #[source]
        source: io::Error,
    },
    #[error("connecting to {address}")]
    Connect {
        address: String,
        #[source]
        source: zbus::Error,
    },
    #[error("taking the name {name}")]
    Name {
        name: String,
        #[source]
        source: zbus::Error,
    },
    #[error("{name} has an owner already: do the fakes run twice?")]
    NameTaken { name: String },
    #[error("listening on {path}")]
    Listen {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing {path}")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("encoding {path}")]
    Encode {
        path: PathBuf,
        #[source]
        source: png::EncodingError,
    },
}

/// The fakes a command line can name. All but `all`, which takes `reset` only, have the ops of
/// `control.rs`.
const FAKES: [&str; 14] = [
    "all",
    "backlight",
    "bluetooth",
    "greetd",
    "hwmon",
    "logind",
    "media",
    "network",
    "pad",
    "polkit",
    "power-profiles",
    "rfkill",
    "tray",
    "upower",
];

/// What a scenario file holds: one section per fake, and a fake without its section doesn't run.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Scenario {
    network: Option<network::Scenario>,
    bluetooth: Option<bluetooth::Scenario>,
    upower: Option<power::UPowerScenario>,
    power_profiles: Option<power::ProfilesScenario>,
    #[serde(default)]
    media: Vec<media::Scenario>,
    #[serde(default)]
    tray: Vec<tray::Scenario>,
    logind: Option<logind::Scenario>,
    polkitd: Option<polkitd::Scenario>,
    rfkill: Option<rfkill::Scenario>,
    greetd: Option<greetd::Scenario>,
    pad: Option<pad::Scenario>,
    backlight: Option<backlight::Scenario>,
    hwmon: Option<hwmon::Scenario>,
}

/// Runs the command line of `headless-fakes`: a scenario file to serve, or a command for a fake
/// that serves.
///
/// # Errors
///
/// When the process isn't in a headless session, the command line fits no usage, or a fake can't
/// start or refuses.
pub fn run() -> Result<(), Error> {
    // before anything else: nothing may reach a bus outside the session
    let session = session(env::var_os(SESSION_MARKER))?;
    let words: Vec<OsString> = env::args_os().skip(1).collect();
    let utf8 = |words: &[OsString]| -> Result<Vec<String>, Error> {
        words
            .iter()
            .map(|word| word.to_str().map(str::to_owned).ok_or(Error::Usage))
            .collect()
    };
    let file = match words.as_slice() {
        [] => None,
        [first, ..] if first.to_str().is_some_and(|name| FAKES.contains(&name)) => {
            return control::run(&session, &utf8(&words)?);
        }
        [file] => Some(file),
        _ => return Err(Error::Usage),
    };
    let scenario = load(file.map(Path::new))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|source| Error::Runtime { source })?;
    runtime.block_on(async {
        let started = start(scenario, &session).await?;
        info!(fakes = started.join(", "), "fakes ready");
        // `headless stop` ends the process; until then the tasks answer
        std::future::pending::<()>().await;
        Ok(())
    })
}

/// The session's directory, with both of its buses.
fn session(marker: Option<OsString>) -> Result<PathBuf, Error> {
    let session = PathBuf::from(
        marker
            .filter(|marker| !marker.is_empty())
            .ok_or(Error::NotInSession)?,
    );
    for bus in [system_bus(&session), session_bus(&session)] {
        if !bus.exists() {
            return Err(Error::NoBus { path: bus });
        }
    }
    Ok(session)
}

fn system_bus(session: &Path) -> PathBuf {
    session.join("system-bus")
}

fn session_bus(session: &Path) -> PathBuf {
    session.join("runtime/bus")
}

/// Where a greeter finds the fake greetd: the `GREETD_SOCK` the headless tool exports.
fn greetd_socket(session: &Path) -> PathBuf {
    session.join("runtime/greetd.sock")
}

fn address(socket: &Path) -> String {
    format!("unix:path={}", socket.display())
}

fn scenario_names() -> String {
    SCENARIOS
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The scenario that comes with the fakes under `name`, with or without its `.toml`.
fn embedded(name: &str) -> Option<&'static str> {
    let name = name.strip_suffix(".toml").unwrap_or(name);
    SCENARIOS
        .iter()
        .find_map(|&(known, text)| (known == name).then_some(text))
}

fn load(file: Option<&Path>) -> Result<Scenario, Error> {
    let (scenario, text) = match file {
        Some(path) if path.is_file() => (
            path.display().to_string(),
            fs::read_to_string(path).map_err(|source| Error::Read {
                path: path.to_owned(),
                source,
            })?,
        ),
        Some(path) => {
            let name = path.to_string_lossy();
            let text = embedded(&name).ok_or_else(|| Error::NoScenario {
                name: name.clone().into_owned(),
            })?;
            (name.into_owned(), text.to_owned())
        }
        None => ("the default scenario".to_owned(), LAPTOP.to_owned()),
    };
    toml::from_str(&text).map_err(|source| Error::Parse { scenario, source })
}

/// Starts each fake the scenario names, and returns their names.
async fn start(scenario: Scenario, session: &Path) -> Result<Vec<&'static str>, Error> {
    let system = address(&system_bus(session));
    let user = address(&session_bus(session));
    let registry = Arc::new(control::Registry::default());
    let started = start_on(scenario, session, [&system, &user], &registry).await?;
    control::listen(&control::socket(session), registry)?;
    Ok(started)
}

/// [`start`] on the buses at `[system, user]`, with the fakes in `registry`.
async fn start_on(
    scenario: Scenario,
    session: &Path,
    [system, user]: [&str; 2],
    registry: &control::Registry,
) -> Result<Vec<&'static str>, Error> {
    let mut started = Vec::new();
    if let Some(network) = scenario.network {
        network::start(system, network, registry).await?;
        started.push("NetworkManager");
    }
    if let Some(bluetooth) = scenario.bluetooth {
        bluetooth::start(system, bluetooth, registry).await?;
        started.push("BlueZ");
    }
    if let Some(upower) = scenario.upower {
        power::start_upower(system, upower, registry).await?;
        started.push("UPower");
    }
    if let Some(profiles) = scenario.power_profiles {
        power::start_profiles(system, profiles, registry).await?;
        started.push("power profiles");
    }
    if !scenario.media.is_empty() {
        media::start(user, scenario.media, &session.join("fakes"), registry).await?;
        started.push("MPRIS");
    }
    if !scenario.tray.is_empty() {
        tray::start(user, scenario.tray, registry).await?;
        started.push("tray");
    }
    if let Some(logind) = scenario.logind {
        logind::start(system, logind, session, registry).await?;
        started.push("logind");
    }
    if let Some(polkitd) = scenario.polkitd {
        polkitd::start(system, polkitd, registry).await?;
        started.push("polkitd");
    }
    if scenario.rfkill.is_some() {
        rfkill::start(session, registry)?;
        started.push("rfkill");
    }
    if let Some(greetd) = scenario.greetd {
        greetd::start(&greetd_socket(session), &greetd, registry)?;
        started.push("greetd");
    }
    if let Some(pad) = scenario.pad {
        pad::start(session, pad, registry).await?;
        started.push("pad");
    }
    if let Some(backlight) = scenario.backlight {
        backlight::start(session, &backlight, registry)?;
        started.push("backlight");
    }
    if let Some(hwmon) = scenario.hwmon {
        hwmon::start(session, &hwmon, registry)?;
        started.push("hwmon");
    }
    Ok(started)
}

#[cfg(test)]
mod behaviour;

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn the_default_scenario_parses() {
        let scenario = load(None).unwrap();
        assert!(scenario.network.is_some());
        assert!(scenario.bluetooth.is_some());
        assert!(scenario.upower.is_some());
        assert!(scenario.power_profiles.is_some());
        assert!(!scenario.media.is_empty());
        assert!(!scenario.tray.is_empty());
        assert!(scenario.logind.is_some());
        assert!(scenario.polkitd.is_some());
        assert!(scenario.rfkill.is_some());
        assert!(scenario.pad.is_some());
        assert!(scenario.backlight.is_some());
        assert!(scenario.hwmon.is_some());
    }

    #[test]
    fn every_embedded_scenario_parses() {
        for (name, text) in SCENARIOS {
            toml::from_str::<Scenario>(text).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }

    #[test]
    fn a_scenario_is_found_by_its_name_or_its_path() {
        let greeter = load(Some(Path::new("greeter"))).unwrap();
        assert!(greeter.greetd.is_some() && greeter.network.is_none());
        assert!(
            load(Some(Path::new("greeter.toml")))
                .unwrap()
                .greetd
                .is_some()
        );
        assert!(
            load(Some(Path::new("slow-sensor")))
                .unwrap()
                .hwmon
                .is_some()
        );
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mine");
        fs::write(&file, "[greetd]\npassword = \"x\"\n").unwrap();
        assert!(load(Some(&file)).unwrap().greetd.is_some());
        // a file wins over a name
        let shadow = dir.path().join("greeter");
        fs::write(&shadow, "").unwrap();
        assert!(load(Some(&shadow)).unwrap().greetd.is_none());
        let error = load(Some(Path::new("nope"))).unwrap_err().to_string();
        assert!(error.contains("nope") && error.contains("greeter, laptop, slow-sensor"));
    }

    #[test]
    fn the_greeter_scenario_parses() {
        let scenario: Scenario = toml::from_str(include_str!("../scenarios/greeter.toml")).unwrap();
        assert!(scenario.greetd.is_some());
        assert!(scenario.logind.is_some());
        assert!(scenario.network.is_none());
    }

    #[test]
    fn refuses_without_the_marker() {
        assert_matches!(session(None), Err(Error::NotInSession));
        assert_matches!(session(Some(OsString::new())), Err(Error::NotInSession));
    }

    #[test]
    fn refuses_a_session_without_buses() {
        let dir = tempfile::tempdir().unwrap();
        assert_matches!(
            session(Some(dir.path().as_os_str().to_owned())),
            Err(Error::NoBus { .. })
        );
    }

    #[test]
    fn a_typo_in_a_scenario_is_an_error() {
        let parsed: Result<Scenario, _> = toml::from_str("[netwrok]\n");
        assert!(parsed.is_err());
    }
}
