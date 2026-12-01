//! Fake game controllers for the pad service, which the session points at them
//! (`ATRIA_TEST_PAD_CONTROLLERS`): each controller is a Unix socket named like an evdev node in
//! `input/` of the session's runtime directory, with its description beside it as JSON. Desktop
//! mode's virtual pointer and keyboard go to the session's compositor. Nothing here touches the
//! machine's `/dev/input`.
//!
//! A test drives the controllers through the control socket (`control.rs`), one op per command,
//! which `headless-fakes pad COMMAND…` sends and prints the answer of; `reset` plugs out what a
//! test plugged in and plugs in the scenario's controllers:
//!
//! - `plug [playstation|xbox]` connects a controller, as `event20`, `event21`, …
//! - `unplug NODE`
//! - `press|release|tap [NODE] BUTTON`: `up`, `down`, `left`, `right`, `cross`, `circle`,
//!   `triangle`, `square`, `l1`, `r1`, `l2`, `r2`, or `ps` (held 0.4 s, the PS button opens the
//!   wheel)
//! - `stick [NODE] X Y`: the left stick, each from -1 to 1, right and down positive
//! - `status`: each controller and whether it's grabbed
//!
//! Without a `NODE`, a command is for the first controller.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_long;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixListener;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::Error;
use crate::control::{self, Fake, Plain, Registry};
use crate::faults::Tape;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

/// A `struct input_event`'s timestamp, then type, code, and value.
const TIME: usize = 2 * size_of::<c_long>();
#[cfg(test)]
const EVENT: usize = TIME + 8;
/// The sticks' range, as hid-playstation reports.
const STICK_MAX: f64 = 255.0;
const FIRST_NODE: u32 = 20;

/// The `[pad]` section: the controllers plugged in at the start; more come with `plug`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    #[serde(default)]
    controllers: Vec<Kind>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Playstation,
    Xbox,
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text {
            "playstation" => Ok(Self::Playstation),
            "xbox" => Ok(Self::Xbox),
            other => Err(format!("`{other}` is not playstation or xbox")),
        }
    }
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Playstation => "playstation",
            Self::Xbox => "xbox",
        }
    }

    /// What the driver says of the device, as the pad crate's tests describe a `DualSense` and an
    /// Xbox 360 pad.
    fn description(self, node: &str) -> serde_json::Value {
        let axis = |code: u16, min: i32, max: i32| json!({"code": code, "min": min, "max": max, "flat": 0});
        let (name, driver) = match self {
            Self::Playstation => (
                "Sony Interactive Entertainment DualSense Wireless Controller",
                "playstation",
            ),
            Self::Xbox => ("Microsoft X-Box 360 pad", "xpad"),
        };
        json!({
            "name": name,
            "phys": format!("fake/{node}"),
            "uniq": "",
            "sysfs": format!("/sys/devices/fake/{node}/input/{node}"),
            "driver": driver,
            "keys": [
                BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_TL2, BTN_TR2, BTN_SELECT,
                BTN_START, BTN_MODE, BTN_THUMBL, BTN_THUMBR,
            ],
            "axes": [
                axis(ABS_X, 0, 255), axis(ABS_Y, 0, 255), axis(ABS_RX, 0, 255),
                axis(ABS_RY, 0, 255), axis(ABS_Z, 0, 255), axis(ABS_RZ, 0, 255),
                axis(ABS_HAT0X, -1, 1), axis(ABS_HAT0Y, -1, 1),
            ],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Button {
    Up,
    Down,
    Left,
    Right,
    Cross,
    Circle,
    Triangle,
    Square,
    L1,
    R1,
    L2,
    R2,
    Guide,
    Start,
    Select,
    L3,
    R3,
}

impl FromStr for Button {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        Ok(match text {
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            "cross" => Self::Cross,
            "circle" => Self::Circle,
            "triangle" => Self::Triangle,
            "square" => Self::Square,
            "l1" => Self::L1,
            "r1" => Self::R1,
            "l2" => Self::L2,
            "r2" => Self::R2,
            "guide" | "ps" => Self::Guide,
            "start" => Self::Start,
            "select" => Self::Select,
            "l3" => Self::L3,
            "r3" => Self::R3,
            other => return Err(format!("`{other}` is not a button")),
        })
    }
}

impl Button {
    /// The key code, for a controller of `kind`: xpad swaps its top and left face buttons.
    fn code(self, kind: Kind) -> Option<u16> {
        let xpad = kind == Kind::Xbox;
        Some(match self {
            Self::Cross => BTN_SOUTH,
            Self::Circle => BTN_EAST,
            Self::Triangle if xpad => BTN_WEST,
            Self::Triangle => BTN_NORTH,
            Self::Square if xpad => BTN_NORTH,
            Self::Square => BTN_WEST,
            Self::L1 => BTN_TL,
            Self::R1 => BTN_TR,
            Self::L2 => BTN_TL2,
            Self::R2 => BTN_TR2,
            Self::Guide => BTN_MODE,
            Self::Start => BTN_START,
            Self::Select => BTN_SELECT,
            Self::L3 => BTN_THUMBL,
            Self::R3 => BTN_THUMBR,
            Self::Up | Self::Down | Self::Left | Self::Right => return None,
        })
    }
}

/// A controller plugged in: its socket's task, the connection the service made, and what's held.
#[derive(Debug)]
struct Controller {
    kind: Kind,
    stream: Arc<Mutex<Option<OwnedWriteHalf>>>,
    grabbed: Arc<AtomicBool>,
    held: BTreeSet<Button>,
    task: JoinHandle<()>,
}

#[derive(Debug)]
struct Pads {
    input: PathBuf,
    controllers: BTreeMap<String, Controller>,
}

/// Plugs in the scenario's controllers and takes commands. The service's own calls are files and
/// sockets, so there is nothing to record or fail; `reset` plugs out what a test plugged in and
/// plugs in the scenario's again.
pub(crate) async fn start(
    session: &Path,
    scenario: Scenario,
    registry: &Registry,
) -> Result<(), Error> {
    let input = input_directory(session);
    fs::create_dir_all(&input).map_err(|source| Error::Write {
        path: input.clone(),
        source,
    })?;
    let pads = Arc::new(Mutex::new(Pads {
        input,
        controllers: BTreeMap::new(),
    }));
    let at_start = scenario.controllers;
    {
        let mut pads = pads.lock().await;
        for kind in &at_start {
            pads.plug(*kind)?;
        }
    }
    let reset = Arc::clone(&pads);
    let part = Plain::new("pad", Arc::new(Tape::default()), move || {
        let pads = Arc::clone(&reset);
        let at_start = at_start.clone();
        async move {
            let mut pads = pads.lock().await;
            let nodes: Vec<String> = pads.controllers.keys().cloned().collect();
            for node in nodes {
                // gone already is gone
                pads.unplug(&node).unwrap_or_default();
            }
            for kind in at_start {
                if let Err(error) = pads.plug(kind) {
                    warn!(%error, "pad: plugging in the scenario's controller failed");
                }
            }
        }
    });
    registry.register(Fake::new("pad", vec![part]).with(move |op, args| {
        let pads = Arc::clone(&pads);
        async move {
            debug!(op, ?args, "pad: command");
            let mut words = vec![op.as_str()];
            words.extend(args.iter().map(String::as_str));
            let text = pads.lock().await.command(words).await?;
            Ok(format!("{text}\n"))
        }
    }));
    Ok(())
}

/// Where the pad service looks for controllers: `ATRIA_TEST_PAD_CONTROLLERS`.
pub(crate) fn input_directory(session: &Path) -> PathBuf {
    session.join("runtime/input")
}

impl Pads {
    fn plug(&mut self, kind: Kind) -> Result<String, Error> {
        let number = (FIRST_NODE..FIRST_NODE + 64)
            .find(|number| !self.controllers.contains_key(&format!("event{number}")))
            .unwrap_or(FIRST_NODE);
        let node = format!("event{number}");
        let socket = self.input.join(&node);
        let described = |source| Error::Write {
            path: self.input.join(format!("{node}.json")),
            source,
        };
        // the description first: the service reads it as soon as the socket appears
        fs::write(
            self.input.join(format!("{node}.json")),
            kind.description(&node).to_string(),
        )
        .map_err(described)?;
        let listener = control::bind(&socket)?;
        let stream = Arc::new(Mutex::new(None));
        let grabbed = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(connections(
            node.clone(),
            listener,
            Arc::clone(&stream),
            Arc::clone(&grabbed),
        ));
        info!(node, kind = kind.name(), "pad: plugged in");
        self.controllers.insert(
            node.clone(),
            Controller {
                kind,
                stream,
                grabbed,
                held: BTreeSet::new(),
                task,
            },
        );
        Ok(node)
    }

    fn unplug(&mut self, node: &str) -> Result<(), String> {
        let controller = self
            .controllers
            .remove(node)
            .ok_or_else(|| format!("no controller {node}"))?;
        controller.task.abort();
        for name in [node.to_owned(), format!("{node}.json")] {
            // the service saw the socket go; a missing file is the same
            let _removed = fs::remove_file(self.input.join(name));
        }
        info!(node, "pad: unplugged");
        Ok(())
    }

    async fn command(&mut self, words: Vec<&str>) -> Result<String, String> {
        let (&verb, rest) = words.split_first().ok_or("an empty command")?;
        match verb {
            "plug" => {
                let kind = match rest {
                    [] => Kind::Playstation,
                    [kind] => kind.parse()?,
                    _ => return Err("usage: plug [playstation|xbox]".into()),
                };
                self.plug(kind).map_err(|error| error.to_string())
            }
            "unplug" => match rest {
                [node] => self.unplug(node).map(|()| String::new()),
                _ => Err("usage: unplug NODE".into()),
            },
            "press" | "release" | "tap" => {
                let (node, button) = self.target(rest, 1)?;
                let button: Button = button
                    .first()
                    .ok_or("usage: press|release|tap [NODE] BUTTON")?
                    .parse()?;
                match verb {
                    "press" => self.set(&node, button, true).await?,
                    "release" => self.set(&node, button, false).await?,
                    _ => {
                        self.set(&node, button, true).await?;
                        self.set(&node, button, false).await?;
                    }
                }
                Ok(node)
            }
            "stick" => {
                let (node, axes) = self.target(rest, 2)?;
                let [x, y] = axes else {
                    return Err("usage: stick [NODE] X Y".into());
                };
                let value = |text: &str| {
                    text.parse::<f64>()
                        .ok()
                        .filter(|number| number.is_finite())
                        .ok_or_else(|| format!("`{text}` is not a number"))
                };
                let (x, y) = (value(x)?, value(y)?);
                self.send(&node, &[(EV_ABS, ABS_X, axis(x)), (EV_ABS, ABS_Y, axis(y))])
                    .await?;
                Ok(node)
            }
            "status" => Ok(self.status()),
            other => Err(format!("unknown command `{other}`")),
        }
    }

    /// The controller a command names in `words`' first place, or the first one, and the rest.
    fn target<'a>(
        &self,
        words: &'a [&'a str],
        arguments: usize,
    ) -> Result<(String, &'a [&'a str]), String> {
        let (node, rest) = match words.split_first() {
            Some((first, rest)) if words.len() > arguments => (Some((*first).to_owned()), rest),
            _ => (None, words),
        };
        let node = match node {
            Some(node) => node,
            None => self
                .controllers
                .keys()
                .next()
                .cloned()
                .ok_or("no controller is plugged in")?,
        };
        if self.controllers.contains_key(&node) {
            Ok((node, rest))
        } else {
            Err(format!("no controller {node}"))
        }
    }

    async fn set(&mut self, node: &str, button: Button, pressed: bool) -> Result<(), String> {
        let controller = self.controllers.get_mut(node).ok_or("no such controller")?;
        if pressed {
            controller.held.insert(button);
        } else {
            controller.held.remove(&button);
        }
        let kind = controller.kind;
        let held = |button| i32::from(controller.held.contains(&button));
        let event = match button.code(kind) {
            Some(code) => (EV_KEY, code, i32::from(pressed)),
            None => match button {
                Button::Left | Button::Right => {
                    (EV_ABS, ABS_HAT0X, held(Button::Right) - held(Button::Left))
                }
                _ => (EV_ABS, ABS_HAT0Y, held(Button::Down) - held(Button::Up)),
            },
        };
        self.send(node, &[event]).await
    }

    async fn send(&self, node: &str, events: &[(u16, u16, i32)]) -> Result<(), String> {
        let controller = self.controllers.get(node).ok_or("no such controller")?;
        let mut bytes = Vec::new();
        for &(kind, code, value) in events.iter().chain(&[(EV_SYN, 0, 0)]) {
            bytes.extend_from_slice(&[0; TIME]);
            bytes.extend_from_slice(&kind.to_ne_bytes());
            bytes.extend_from_slice(&code.to_ne_bytes());
            bytes.extend_from_slice(&value.to_ne_bytes());
        }
        let mut stream = controller.stream.lock().await;
        let stream = stream
            .as_mut()
            .ok_or_else(|| format!("the pad service hasn't connected to {node}"))?;
        stream
            .write_all(&bytes)
            .await
            .map_err(|error| format!("writing to {node}: {error}"))
    }

    fn status(&self) -> String {
        self.controllers
            .iter()
            .map(|(node, controller)| {
                format!(
                    "{node} {} grabbed={}",
                    controller.kind.name(),
                    controller.grabbed.load(Ordering::Relaxed)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// A stick's position from -1 to 1 as the axis value.
#[expect(
    clippy::cast_possible_truncation,
    reason = "clamped to 0..=255 before the conversion"
)]
fn axis(position: f64) -> i32 {
    (f64::midpoint(position.clamp(-1.0, 1.0), 1.0) * STICK_MAX).round() as i32
}

/// Serves the service's connections to one controller's socket: events go out through `stream`,
/// and what it writes back (`1` for a grab taken, `0` given back) is `grabbed`.
async fn connections(
    node: String,
    listener: UnixListener,
    stream: Arc<Mutex<Option<OwnedWriteHalf>>>,
    grabbed: Arc<AtomicBool>,
) {
    loop {
        let (connection, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                warn!(node, %error, "pad: accepting the service failed");
                return;
            }
        };
        let (mut read, write) = connection.into_split();
        *stream.lock().await = Some(write);
        info!(node, "pad: the service connected");
        let mut byte = [0];
        while let Ok(1) = read.read(&mut byte).await {
            let grab = byte == *b"1";
            grabbed.store(grab, Ordering::Relaxed);
            info!(node, grab, "pad: grab");
        }
        *stream.lock().await = None;
        grabbed.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::UnixStream;

    use super::*;

    async fn read_events(stream: &mut UnixStream, count: usize) -> Vec<(u16, u16, i32)> {
        let mut bytes = vec![0; count * EVENT];
        stream.read_exact(&mut bytes).await.unwrap();
        bytes
            .chunks(EVENT)
            .map(|event| {
                let (kind, rest) = event[TIME..].split_at(2);
                let (code, value) = rest.split_at(2);
                (
                    u16::from_ne_bytes(kind.try_into().unwrap()),
                    u16::from_ne_bytes(code.try_into().unwrap()),
                    i32::from_ne_bytes(value.try_into().unwrap()),
                )
            })
            .collect()
    }

    #[test]
    fn sticks_span_the_axis() {
        assert_eq!(axis(-1.0), 0);
        assert_eq!(axis(1.0), 255);
        assert_eq!(axis(7.0), 255);
    }

    #[tokio::test]
    async fn a_command_becomes_the_events_the_service_reads() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path();
        fs::create_dir_all(session.join("runtime")).unwrap();
        let input = input_directory(session);
        fs::create_dir_all(&input).unwrap();
        let mut control = Pads {
            input: input.clone(),
            controllers: BTreeMap::new(),
        };
        control.plug(Kind::Xbox).unwrap();
        let description = fs::read_to_string(input.join("event20.json")).unwrap();
        assert!(description.contains("xpad"));
        let node = control.plug(Kind::Playstation).unwrap();
        assert_eq!(node, "event21");
        let mut second = UnixStream::connect(input.join(&node)).await.unwrap();

        control.command(vec!["press", "up"]).await.unwrap_err();
        // the accept loop stores the connection a moment after connecting
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while control.command(vec!["press", &node, "up"]).await.is_err() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        control.command(vec!["press", &node, "left"]).await.unwrap();
        control.command(vec!["tap", &node, "cross"]).await.unwrap();
        control
            .command(vec!["stick", &node, "1", "0"])
            .await
            .unwrap();
        assert_eq!(
            read_events(&mut second, 8).await,
            [
                (EV_ABS, ABS_HAT0Y, -1),
                (EV_SYN, 0, 0),
                (EV_ABS, ABS_HAT0X, -1),
                (EV_SYN, 0, 0),
                (EV_KEY, BTN_SOUTH, 1),
                (EV_SYN, 0, 0),
                (EV_KEY, BTN_SOUTH, 0),
                (EV_SYN, 0, 0),
            ]
        );
        assert_eq!(
            read_events(&mut second, 3).await,
            [(EV_ABS, ABS_X, 255), (EV_ABS, ABS_Y, 128), (EV_SYN, 0, 0)]
        );
        control.command(vec!["unplug", &node]).await.unwrap();
        assert!(!input.join(&node).exists());
    }
}
