//! A fake UPower and a fake power profiles daemon on the system bus. UPower has line power, a
//! laptop battery that drains or charges by its rate once a minute, as UPower polls it, and
//! peripherals with batteries of their own; its display device sums up the batteries that power
//! the computer. The profiles daemon owns its current name and its legacy one, as
//! power-profiles-daemon does, and a profile set through either shows on both.

use std::env;

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::sleep;
use zbus::{OwnedVariant, Variant};

use crate::Error;
use crate::bus::{self, Call, INVALID_ARGS, Method, PROPERTIES, Reply, Served, Spec, Tree, props};
use crate::control::{Fake, Part, Registry};

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const DEVICE: &str = "org.freedesktop.UPower.Device";
const DEVICES: &str = "/org/freedesktop/UPower/devices";
const DISPLAY_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const LINE_POWER: &str = "line_power_AC";
const PROFILES: &str = "org.freedesktop.UPower.PowerProfiles";
const PROFILES_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
const LEGACY: &str = "net.hadess.PowerProfiles";
const LEGACY_PATH: &str = "/net/hadess/PowerProfiles";
const READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";

/// How often batteries are read again.
const POLL: Duration = Duration::from_secs(60);
/// While this variable is set the battery holds still instead of draining once a minute, and the
/// MPRIS players keep their tracks instead of moving on when one ends: the bench's idle window
/// must not see the data change.
pub(crate) const STILL: &str = "HEADLESS_FAKES_STILL";

// UpDeviceState
const CHARGING: u32 = 1;
const DISCHARGING: u32 = 2;
const EMPTY: u32 = 3;
const FULLY_CHARGED: u32 = 4;
const PENDING_CHARGE: u32 = 5;
const PENDING_DISCHARGE: u32 = 6;

/// The names `headless-fakes upower set` takes for UPower's states.
const STATES: [(&str, u32); 6] = [
    ("charging", CHARGING),
    ("discharging", DISCHARGING),
    ("empty", EMPTY),
    ("fully-charged", FULLY_CHARGED),
    ("pending-charge", PENDING_CHARGE),
    ("pending-discharge", PENDING_DISCHARGE),
];

/// The name of the display device in `headless-fakes upower set`.
const DISPLAY: &str = "display";

/// The `[upower]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct UPowerScenario {
    /// Whether the computer is plugged in.
    #[serde(default)]
    line_power: bool,
    #[serde(default, rename = "device")]
    devices: Vec<DeviceScenario>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct DeviceScenario {
    kind: Kind,
    /// The last part of its object path, such as `battery_BAT0`; made from the kind without.
    name: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    vendor: String,
    percentage: f64,
    /// Watt-hours when full.
    #[serde(default = "fifty")]
    energy_full: f64,
    /// Watts it drains at on battery, or charges at on line power; 0 holds it still.
    #[serde(default)]
    rate: f64,
    /// Whether it powers the computer: a battery does, a peripheral doesn't.
    power_supply: Option<bool>,
}

fn fifty() -> f64 {
    50.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Battery,
    Ups,
    Mouse,
    Keyboard,
    Phone,
    Tablet,
    GamingInput,
    Pen,
    Touchpad,
    Headset,
    Headphones,
}

impl Kind {
    /// `UpDeviceKind`, and its name in object paths.
    fn upower(self) -> (u32, &'static str) {
        match self {
            Self::Battery => (2, "battery"),
            Self::Ups => (3, "ups"),
            Self::Mouse => (5, "mouse"),
            Self::Keyboard => (6, "keyboard"),
            Self::Phone => (8, "phone"),
            Self::Tablet => (10, "tablet"),
            Self::GamingInput => (12, "gaming_input"),
            Self::Pen => (13, "pen"),
            Self::Touchpad => (14, "touchpad"),
            Self::Headset => (17, "headset"),
            Self::Headphones => (19, "headphones"),
        }
    }
}

#[derive(Debug)]
struct Device {
    name: String,
    kind: Kind,
    model: String,
    vendor: String,
    percentage: f64,
    energy_full: f64,
    rate: f64,
    power_supply: bool,
    /// The state a `set` gave it; it follows the line power without one.
    state: Option<u32>,
}

#[derive(Debug)]
pub(crate) struct UPowerModel {
    line_power: bool,
    devices: Vec<Device>,
}

/// The share of its design capacity a fake battery still holds.
const WEAR: f64 = 0.9;

/// A battery's charge as UPower reports it.
#[derive(Debug, Clone, Copy)]
struct Charge {
    percentage: f64,
    energy: f64,
    energy_full: f64,
    energy_full_design: f64,
    rate: f64,
    state: u32,
    time_to_empty: i64,
    time_to_full: i64,
}

impl Charge {
    fn of(
        percentage: f64,
        energy_full: f64,
        rate: f64,
        line_power: bool,
        set_state: Option<u32>,
    ) -> Self {
        let energy = energy_full * percentage / 100.0;
        let state = if let Some(state) = set_state {
            state
        } else if !line_power {
            DISCHARGING
        } else if percentage >= 100.0 {
            FULLY_CHARGED
        } else {
            CHARGING
        };
        let hours = |energy: f64| {
            if rate > 0.0 {
                seconds(energy / rate * 3600.0)
            } else {
                0
            }
        };
        Self {
            percentage,
            energy,
            energy_full,
            energy_full_design: energy_full / WEAR,
            rate: if state == FULLY_CHARGED { 0.0 } else { rate },
            state,
            time_to_empty: if state == DISCHARGING {
                hours(energy)
            } else {
                0
            },
            time_to_full: if state == CHARGING {
                hours(energy_full - energy)
            } else {
                0
            },
        }
    }

    /// `WarningLevel`, by UPower's default thresholds: low at 20 %, critical at 5 %, action at
    /// 2 %, only while discharging.
    fn warning(self) -> u32 {
        match self.percentage {
            _ if self.state != DISCHARGING => 1,
            level if level <= 2.0 => 5,
            level if level <= 5.0 => 4,
            level if level <= 20.0 => 3,
            _ => 1,
        }
    }

    /// The icon UPower names, in tens.
    fn icon(self) -> String {
        if self.state == FULLY_CHARGED {
            return "battery-level-100-charged-symbolic".to_owned();
        }
        let tens = (1..=10)
            .rev()
            .find(|tens| self.percentage >= f64::from(*tens) * 10.0 - 5.0)
            .unwrap_or_default()
            * 10;
        let charging = if self.state == CHARGING {
            "-charging"
        } else {
            ""
        };
        format!("battery-level-{tens}{charging}-symbolic")
    }
}

/// Whole seconds, for UPower's `TimeToEmpty` and `TimeToFull`.
fn seconds(value: f64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a whole number of seconds within a year: the cast is exact"
    )]
    let whole = value.clamp(0.0, 365.0 * 86400.0).floor() as i64;
    whole
}

impl UPowerModel {
    fn new(scenario: UPowerScenario) -> Self {
        let mut devices = Vec::new();
        for (index, device) in scenario.devices.into_iter().enumerate() {
            let (_, kind_name) = device.kind.upower();
            let name = device.name.unwrap_or_else(|| {
                if device.kind == Kind::Battery {
                    format!("battery_BAT{index}")
                } else {
                    format!("{kind_name}_dev_{index}")
                }
            });
            devices.push(Device {
                name,
                kind: device.kind,
                model: device.model,
                vendor: device.vendor,
                percentage: device.percentage.clamp(0.0, 100.0),
                energy_full: device.energy_full,
                rate: device.rate,
                power_supply: device.power_supply.unwrap_or(device.kind == Kind::Battery),
                state: None,
            });
        }
        Self {
            line_power: scenario.line_power,
            devices,
        }
    }

    fn charge(&self, device: &Device) -> Charge {
        // peripherals report no line power; theirs is their own
        let charging = device.power_supply && self.line_power;
        Charge::of(
            device.percentage,
            device.energy_full,
            device.rate,
            charging,
            device.state,
        )
    }

    /// A minute of draining or charging.
    fn poll(&mut self) {
        let minute = POLL.as_secs_f64() / 3600.0;
        let line_power = self.line_power;
        for device in &mut self.devices {
            if device.energy_full <= 0.0 {
                continue;
            }
            let change = device.rate * minute / device.energy_full * 100.0;
            match Charge::of(
                device.percentage,
                device.energy_full,
                device.rate,
                device.power_supply && line_power,
                device.state,
            )
            .state
            {
                CHARGING => device.percentage = (device.percentage + change).min(100.0),
                DISCHARGING => device.percentage = (device.percentage - change).max(0.0),
                _ => {}
            }
        }
    }

    /// The display device: the batteries that power the computer, summed up.
    fn display(&self) -> Option<Charge> {
        let supplies: Vec<&Device> = self
            .devices
            .iter()
            .filter(|device| device.power_supply)
            .collect();
        if supplies.is_empty() {
            return None;
        }
        let energy_full: f64 = supplies.iter().map(|device| device.energy_full).sum();
        let energy: f64 = supplies
            .iter()
            .map(|device| device.energy_full * device.percentage / 100.0)
            .sum();
        let rate: f64 = supplies.iter().map(|device| device.rate).sum();
        let percentage = if energy_full > 0.0 {
            energy / energy_full * 100.0
        } else {
            0.0
        };
        let state = supplies.first().and_then(|device| device.state);
        Some(Charge::of(
            percentage,
            energy_full,
            rate,
            self.line_power,
            state,
        ))
    }

    /// Gives the display device's batteries, or the device `name`, a charge and a state; for the
    /// display device it also sets the computer's line power, off only if the state is
    /// discharging. `Err` says what is wrong.
    fn set(&mut self, name: &str, percentage: f64, state: u32) -> Result<(), String> {
        if name == DISPLAY {
            if !self.devices.iter().any(|device| device.power_supply) {
                return Err("the computer has no battery".to_owned());
            }
            self.line_power = state != DISCHARGING;
        }
        let mut found = false;
        for device in &mut self.devices {
            if device.name == name || (name == DISPLAY && device.power_supply) {
                device.percentage = percentage;
                device.state = Some(state);
                found = true;
            }
        }
        if found {
            Ok(())
        } else {
            Err(format!("no device {name}"))
        }
    }
}

fn charge_props(charge: Charge) -> [(&'static str, Variant<'static>); 10] {
    [
        ("Percentage", Variant::from(charge.percentage)),
        ("Energy", Variant::from(charge.energy)),
        ("EnergyFull", Variant::from(charge.energy_full)),
        ("EnergyFullDesign", Variant::from(charge.energy_full_design)),
        ("EnergyRate", Variant::from(charge.rate)),
        ("State", Variant::from(charge.state)),
        ("TimeToEmpty", Variant::from(charge.time_to_empty)),
        ("TimeToFull", Variant::from(charge.time_to_full)),
        ("WarningLevel", Variant::from(charge.warning())),
        ("IconName", Variant::from(charge.icon())),
    ]
}

fn render_upower(model: &UPowerModel) -> Tree {
    let mut tree = Tree::default();
    tree.add(
        UPOWER_PATH,
        UPOWER,
        props([
            ("DaemonVersion", Variant::from("1.90.9")),
            ("OnBattery", Variant::from(!model.line_power)),
            ("LidIsClosed", Variant::from(false)),
            ("LidIsPresent", Variant::from(true)),
        ]),
    );
    tree.add(
        &format!("{DEVICES}/{LINE_POWER}"),
        DEVICE,
        props([
            ("NativePath", Variant::from("AC")),
            ("Type", Variant::from(1_u32)),
            ("PowerSupply", Variant::from(true)),
            ("Online", Variant::from(model.line_power)),
            ("IsPresent", Variant::from(false)),
            ("IconName", Variant::from("ac-adapter-symbolic")),
        ]),
    );
    for device in &model.devices {
        let (kind, _) = device.kind.upower();
        let mut entries = props([
            ("NativePath", Variant::from(device.name.clone())),
            ("Vendor", Variant::from(device.vendor.clone())),
            ("Model", Variant::from(device.model.clone())),
            ("Serial", Variant::from("")),
            ("Type", Variant::from(kind)),
            ("PowerSupply", Variant::from(device.power_supply)),
            ("IsPresent", Variant::from(true)),
            ("IsRechargeable", Variant::from(true)),
            ("Online", Variant::from(false)),
            ("HasHistory", Variant::from(false)),
            ("HasStatistics", Variant::from(false)),
            // UpDeviceTechnology: lithium ion
            ("Technology", Variant::from(1_u32)),
            ("Capacity", Variant::from(100.0_f64)),
            // UpDeviceLevel: none, the percentage is exact
            ("BatteryLevel", Variant::from(1_u32)),
        ]);
        entries.extend(
            charge_props(model.charge(device)).map(|(name, value)| (name.to_owned(), value)),
        );
        tree.add(&format!("{DEVICES}/{}", device.name), DEVICE, entries);
    }
    let display = model.display();
    let mut entries = props([
        ("NativePath", Variant::from("")),
        (
            "Type",
            Variant::from(if display.is_some() { 2_u32 } else { 0 }),
        ),
        ("PowerSupply", Variant::from(true)),
        ("IsPresent", Variant::from(display.is_some())),
    ]);
    entries.extend(
        charge_props(display.unwrap_or(Charge::of(0.0, 0.0, 0.0, model.line_power, None)))
            .map(|(name, value)| (name.to_owned(), value)),
    );
    tree.add(DISPLAY_PATH, DEVICE, entries);
    tree
}

const UPOWER_METHODS: &[Method] = &[
    Method::new(UPOWER, "EnumerateDevices", &[], &["ao"]),
    Method::new(UPOWER, "GetDisplayDevice", &[], &["o"]),
    Method::new(UPOWER, "GetCriticalAction", &[], &["s"]),
    Method::new(DEVICE, "Refresh", &[], &[]),
];

/// Starts the fake UPower on the bus at `address`.
pub(crate) async fn start_upower(
    address: &str,
    scenario: UPowerScenario,
    registry: &Registry,
) -> Result<(), Error> {
    let at_start = scenario.clone();
    let (connection, calls) = bus::connect(address).await?;
    let served = Served::new(
        connection,
        UPowerModel::new(scenario),
        Spec {
            name: "UPower",
            render: render_upower,
            methods: UPOWER_METHODS,
            object_manager: None,
            quiet: &[],
            unannounced: &[],
        },
    );
    bus::serve(Arc::clone(&served), calls, upower_call);
    served.own(UPOWER).await?;
    served.restore_with(move |model| *model = UPowerModel::new(at_start.clone()));
    let part = Arc::clone(&served) as Arc<dyn Part>;
    let control_served = Arc::clone(&served);
    registry.register(Fake::new("upower", vec![part]).with(move |op, args| {
        let served = Arc::clone(&control_served);
        async move { set(&served, &op, &args).await }
    }));
    if env::var_os(STILL).is_some() {
        return Ok(());
    }
    tokio::spawn(async move {
        loop {
            sleep(POLL).await;
            served.change(UPowerModel::poll).await;
        }
    });
    Ok(())
}

/// `headless-fakes upower set PERCENTAGE STATE [DEVICE]`: sets the display device's batteries,
/// or the device with that object name, and the fake announces it as UPower does.
async fn set(served: &Served<UPowerModel>, op: &str, args: &[String]) -> Result<String, String> {
    let (name, percentage, state) = parse_set(op, args)?;
    served
        .change(|model| model.set(&name, percentage, state))
        .await
        .map(|()| String::new())
}

/// `set PERCENTAGE STATE [DEVICE]`: the device is the display device without one.
fn parse_set(op: &str, args: &[String]) -> Result<(String, f64, u32), String> {
    let usage = || "usage: upower set PERCENTAGE STATE [DEVICE]".to_owned();
    if op != "set" {
        return Err(String::new());
    }
    let (percentage, state, name) = match args {
        [percentage, state] => (percentage, state, DISPLAY),
        [percentage, state, name] => (percentage, state, name.as_str()),
        _ => return Err(usage()),
    };
    let percentage: f64 = percentage
        .parse()
        .ok()
        .filter(|percentage| (0.0..=100.0).contains(percentage))
        .ok_or_else(|| format!("{percentage} is not a percentage from 0 to 100"))?;
    let state = STATES
        .iter()
        .find_map(|(known, value)| (known == state).then_some(*value))
        .ok_or_else(|| {
            let names: Vec<&str> = STATES.iter().map(|(name, _)| *name).collect();
            format!("{state} is not a state: {}", names.join(", "))
        })?;
    Ok((name.to_owned(), percentage, state))
}

async fn upower_call(served: Arc<Served<UPowerModel>>, call: Call) -> Reply {
    match (call.interface.as_str(), call.member.as_str()) {
        (UPOWER, "EnumerateDevices") => call.ok(&served.read(|model| {
            std::iter::once(LINE_POWER)
                .chain(model.devices.iter().map(|device| device.name.as_str()))
                .map(|name| bus::object_path(&format!("{DEVICES}/{name}")))
                .collect::<Vec<_>>()
        })),
        (UPOWER, "GetDisplayDevice") => call.ok(&bus::object_path(DISPLAY_PATH)),
        (UPOWER, "GetCriticalAction") => call.ok(&"PowerOff"),
        (DEVICE, "Refresh") => call.done(),
        (PROPERTIES, "Set") => call.fail(READ_ONLY, "UPower's properties are read-only"),
        _ => call.unknown(),
    }
}

/// The `[power-profiles]` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct ProfilesScenario {
    active: String,
    #[serde(default = "three")]
    profiles: Vec<String>,
    /// Why performance is held back, such as `lap-detected`; empty when it isn't.
    #[serde(default)]
    degraded: String,
}

fn three() -> Vec<String> {
    ["power-saver", "balanced", "performance"]
        .map(str::to_owned)
        .to_vec()
}

/// A profile set through one of the daemon's names, as it received the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// The interface the call set `ActiveProfile` on: `org.freedesktop.UPower.PowerProfiles`, or
    /// `net.hadess.PowerProfiles` for any other name.
    pub name: &'static str,
    pub profile: String,
}

#[derive(Debug)]
pub(crate) struct ProfilesModel {
    active: String,
    profiles: Vec<String>,
    degraded: String,
    /// Only `net.hadess.PowerProfiles` is served, as older daemons do.
    legacy_only: bool,
    sets: mpsc::UnboundedSender<Set>,
    /// The next calls that set the profile wait `slow_by` before they act.
    slows: u32,
    slow_by: Duration,
}

fn render_profiles(model: &ProfilesModel) -> Tree {
    let mut tree = Tree::default();
    let profiles: Vec<_> = model
        .profiles
        .iter()
        .map(|profile| {
            let mut entry = props([
                ("Profile", Variant::from(profile.clone())),
                ("Driver", Variant::from("multiple")),
                ("PlatformDriver", Variant::from("platform_profile")),
            ]);
            if profile != "balanced" {
                entry.insert("CpuDriver".to_owned(), Variant::from("amd_pstate"));
            }
            entry
        })
        .collect();
    for (path, interface) in [(PROFILES_PATH, PROFILES), (LEGACY_PATH, LEGACY)] {
        if model.legacy_only && interface == PROFILES {
            continue;
        }
        tree.add(
            path,
            interface,
            props([
                ("ActiveProfile", Variant::from(model.active.clone())),
                ("Profiles", Variant::from(profiles.clone())),
                ("PerformanceDegraded", Variant::from(model.degraded.clone())),
                ("PerformanceInhibited", Variant::from("")),
                ("Actions", Variant::from(Vec::<String>::new())),
                ("Version", Variant::from("0.30")),
                (
                    "ActiveProfileHolds",
                    Variant::from(
                        Vec::<std::collections::HashMap<String, Variant<'static>>>::new(),
                    ),
                ),
            ]),
        );
    }
    tree
}

/// Starts the fake power profiles daemon on the bus at `address`, under both of its names.
pub(crate) async fn start_profiles(
    address: &str,
    scenario: ProfilesScenario,
    registry: &Registry,
) -> Result<(), Error> {
    if !scenario.profiles.contains(&scenario.active) {
        return Err(Error::Scenario {
            problem: format!(
                "has the active profile {:?}, which isn't among its profiles",
                scenario.active
            ),
        });
    }
    let at_start = scenario.clone();
    let (profiles, _sets) = PowerProfiles::launch(address, Names::Both, scenario).await?;
    profiles.served.restore_with(move |model| {
        model.active.clone_from(&at_start.active);
        model.profiles.clone_from(&at_start.profiles);
        model.degraded.clone_from(&at_start.degraded);
        model.slows = 0;
        model.slow_by = Duration::ZERO;
    });
    let part: Arc<dyn Part> = profiles.served;
    registry.register(Fake::new("power-profiles", vec![part]));
    Ok(())
}

/// Which names a fake power profiles daemon owns.
#[derive(Debug, Clone, Copy)]
pub enum Names {
    /// Both, as power-profiles-daemon since 0.20.
    Both,
    /// Only `net.hadess.PowerProfiles`, as older daemons.
    Legacy,
}

/// A power profiles daemon on the bus at an address, until it is [stopped](Self::stop) or the
/// runtime that started it ends.
#[derive(Debug)]
pub struct PowerProfiles {
    served: Arc<Served<ProfilesModel>>,
}

impl PowerProfiles {
    /// Connects to the bus at `address` and takes the daemon's names there, on the runtime this is
    /// called in, with the three profiles and `active` one of them. Every call that sets the
    /// active profile, accepted or not, is a [`Set`] on the returned receiver.
    ///
    /// # Errors
    ///
    /// When the bus can't be reached or a name has an owner.
    pub async fn start(
        address: &str,
        names: Names,
        active: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Set>), Error> {
        let scenario = ProfilesScenario {
            active: active.to_owned(),
            profiles: three(),
            degraded: String::new(),
        };
        Self::launch(address, names, scenario).await
    }

    async fn launch(
        address: &str,
        names: Names,
        scenario: ProfilesScenario,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Set>), Error> {
        let (sets, received) = mpsc::unbounded_channel();
        let (connection, calls) = bus::connect(address).await?;
        let legacy_only = matches!(names, Names::Legacy);
        let served = Served::new(
            connection,
            ProfilesModel {
                active: scenario.active,
                profiles: scenario.profiles,
                degraded: scenario.degraded,
                legacy_only,
                sets,
                slows: 0,
                slow_by: Duration::ZERO,
            },
            Spec {
                name: "power profiles",
                render: render_profiles,
                methods: &[],
                object_manager: None,
                quiet: &[],
                unannounced: &[],
            },
        );
        bus::serve(Arc::clone(&served), calls, profiles_call);
        if !legacy_only {
            served.own(PROFILES).await?;
        }
        served.own(LEGACY).await?;
        Ok((Self { served }, received))
    }

    /// Changes the active profile, as another program does, and announces it.
    pub async fn set_active(&self, profile: &str) {
        self.served
            .change(|model| profile.clone_into(&mut model.active))
            .await;
    }

    /// The next `calls` calls that set the profile are answered `delay` late: each is received
    /// (and is a [`Set`]), waits, and then acts.
    pub async fn slow_sets(&self, calls: u32, delay: Duration) {
        self.served
            .change(|model| {
                model.slows = calls;
                model.slow_by = delay;
            })
            .await;
    }

    /// Changes why performance is held back (empty when it isn't) and announces it.
    pub async fn set_degraded(&self, reason: &str) {
        self.served
            .change(|model| reason.clone_into(&mut model.degraded))
            .await;
    }

    /// The active profile now.
    pub fn active(&self) -> String {
        self.served.read(|model| model.active.clone())
    }

    /// The daemon leaves the bus, as when it stops.
    pub async fn stop(self) {
        // the connection may be gone already
        self.served
            .connection()
            .clone()
            .close()
            .await
            .unwrap_or_default();
    }
}

async fn profiles_call(served: Arc<Served<ProfilesModel>>, call: Call) -> Reply {
    if (call.interface.as_str(), call.member.as_str()) != (PROPERTIES, "Set") {
        return call.unknown();
    }
    let (interface, name, value) = match call.args::<(String, String, OwnedVariant)>() {
        Ok(args) => args,
        Err(reply) => return reply,
    };
    if name != "ActiveProfile" {
        return call.fail(READ_ONLY, format!("{name} can't be set"));
    }
    let Ok(profile) = String::try_from(value) else {
        return call.fail(INVALID_ARGS, "a profile is a string");
    };
    let named = if interface == PROFILES {
        PROFILES
    } else {
        LEGACY
    };
    let slow = served
        .change(|model| {
            // nobody listens in the session, where the receiver is dropped
            drop(model.sets.send(Set {
                name: named,
                profile: profile.clone(),
            }));
            model.slows.checked_sub(1).map(|left| {
                model.slows = left;
                model.slow_by
            })
        })
        .await;
    if let Some(delay) = slow {
        sleep(delay).await;
    }
    let known = served
        .change(|model| {
            let known = model.profiles.contains(&profile);
            if known {
                model.active.clone_from(&profile);
            }
            known
        })
        .await;
    if known {
        call.done()
    } else {
        call.fail(INVALID_ARGS, format!("no profile {profile}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laptop(line_power: bool) -> UPowerModel {
        let scenario: UPowerScenario = toml::from_str(&format!(
            r#"
            line-power = {line_power}
            [[device]]
            kind = "battery"
            percentage = 50.0
            energy-full = 50.0
            rate = 10.0
            [[device]]
            kind = "mouse"
            model = "Mouse"
            percentage = 70.0
            "#
        ))
        .unwrap();
        UPowerModel::new(scenario)
    }

    #[test]
    fn a_discharging_battery_has_its_time_to_empty() {
        let model = laptop(false);
        let charge = model.display().unwrap();
        assert_eq!(charge.state, DISCHARGING);
        // 25 Wh at 10 W
        assert_eq!(charge.time_to_empty, 9000);
        assert_eq!(charge.time_to_full, 0);
        assert!((charge.energy_full / charge.energy_full_design - WEAR).abs() < 1e-9);
        assert_eq!(charge.icon(), "battery-level-50-symbolic");
        assert_eq!(charge.warning(), 1);
    }

    #[test]
    fn on_line_power_it_charges_and_peripherals_still_discharge() {
        let model = laptop(true);
        let charge = model.display().unwrap();
        assert_eq!(charge.state, CHARGING);
        assert_eq!(charge.time_to_full, 9000);
        assert_eq!(charge.icon(), "battery-level-50-charging-symbolic");
        let mouse = &model.devices[1];
        assert_eq!(model.charge(mouse).state, DISCHARGING);
        assert!(model.devices[0].name.starts_with("battery_"));
    }

    #[test]
    fn a_minute_drains_by_the_rate() {
        let mut model = laptop(false);
        model.poll();
        let percentage = model.devices[0].percentage;
        // 10 W for a minute of 50 Wh
        assert!(
            (percentage - (50.0 - 1.0 / 3.0)).abs() < 1e-9,
            "{percentage}"
        );
    }

    #[test]
    fn a_set_gives_the_display_batteries_a_charge_and_a_state() {
        let mut model = laptop(true);
        assert_eq!(model.set(DISPLAY, 9.0, DISCHARGING), Ok(()));
        assert!(!model.line_power);
        let charge = model.display().unwrap();
        assert_eq!((charge.percentage, charge.state), (9.0, DISCHARGING));
        assert_eq!(model.devices[1].percentage, 70.0, "a peripheral stays");
        assert_eq!(model.set(DISPLAY, 9.0, FULLY_CHARGED), Ok(()));
        assert!(model.line_power);
        assert_eq!(model.display().unwrap().state, FULLY_CHARGED);
        model.poll();
        assert_eq!(model.devices[0].percentage, 9.0, "a full battery holds");
        let mouse = model.devices[1].name.clone();
        assert_eq!(model.set(&mouse, 12.0, CHARGING), Ok(()));
        assert_eq!(model.charge(&model.devices[1]).state, CHARGING);
        assert!(model.set("nothing", 1.0, CHARGING).is_err());
    }

    #[test]
    fn a_set_command_names_a_percentage_a_state_and_maybe_a_device() {
        let parse = |line: &str| {
            let words: Vec<String> = line.split(' ').map(str::to_owned).collect();
            parse_set(&words[0], &words[1..])
        };
        assert_eq!(
            parse("set 9 discharging"),
            Ok((DISPLAY.to_owned(), 9.0, DISCHARGING))
        );
        assert_eq!(
            parse("set 12.5 fully-charged battery_BAT0"),
            Ok(("battery_BAT0".to_owned(), 12.5, FULLY_CHARGED))
        );
        assert!(parse("set 101 charging").is_err());
        assert!(parse("set 9 sleeping").is_err());
        assert!(parse("set 9").is_err());
        assert_eq!(parse("charge 9 charging"), Err(String::new()));
    }

    #[test]
    fn a_low_battery_warns() {
        let charge = Charge::of(4.0, 50.0, 10.0, false, None);
        assert_eq!(charge.warning(), 4);
        assert_eq!(charge.icon(), "battery-level-0-symbolic");
    }

    #[test]
    fn seconds_round_down() {
        assert_eq!(seconds(9000.0), 9000);
        assert_eq!(seconds(12.9), 12);
        assert_eq!(seconds(0.0), 0);
    }
}
