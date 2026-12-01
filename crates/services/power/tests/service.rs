//! The power service on the actor runtime, against a fake UPower and the shared fake power
//! profiles daemon (atria-headless-fakes) on a private `dbus-daemon` that plays the system bus: the
//! state it publishes, how it follows the daemons' signals, setting the profile, either daemon
//! missing, leaving, and coming back, UPower started through D-Bus activation, and what it does
//! only while a window places its element. No test reaches the real daemons. Each test runs on a
//! `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use atria_core::actor::{Ctx, Demand, DemandOf, Needs, Service};
use atria_core::{Availability, UnavailableReason};
use atria_headless_fakes::power::{Names, PowerProfiles, Set};
use atria_power::{
    Backends, Batteries, BatteryLow, Charge, ChargeState, Device, DeviceId, DeviceKind,
    LeaseProfile, Power, PowerBatteryAlert, PowerState, ProfileName, Profiles, ReleaseProfile,
    SetProfile, WarningLevel,
};
use atria_test_support::{PrivateBus, until};
use futures_core::Stream as _;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::timeout;
use zbus::message::Type;
use zbus::object_server::Interface;
use zbus::{Connection, MessageStream, ObjectPath, OwnedObjectPath, Variant};

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const DEVICE: &str = "org.freedesktop.UPower.Device";
const PROFILES: &str = "org.freedesktop.UPower.PowerProfiles";
const LEGACY: &str = "net.hadess.PowerProfiles";

const DISPLAY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const BAT0: &str = "/org/freedesktop/UPower/devices/battery_BAT0";
const AC: &str = "/org/freedesktop/UPower/devices/line_power_AC";
const MOUSE: &str = "/org/freedesktop/UPower/devices/mouse_hidpp_battery_0";
const KEYBOARD: &str = "/org/freedesktop/UPower/devices/keyboard_hidpp_battery_1";

/// Sleeps until `QUIET` after a lease's end.
async fn past(ends_at: SystemTime) {
    tokio::time::sleep(
        ends_at
            .duration_since(SystemTime::now())
            .unwrap_or_default()
            + QUIET,
    )
    .await;
}

/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long something that shouldn't happen is waited for.
const QUIET: Duration = Duration::from_millis(300);
/// A lease that ends by itself within a test, with room for a loaded machine to take that long
/// between the lease and the first look at it.
const SHORT_LEASE: Duration = Duration::from_millis(1500);
/// A lease that a test ends another way, and then waits out: the wait is what shows the end that
/// was due writes nothing, and the lease must not run out before the test's own steps are done.
const LONG_LEASE: Duration = Duration::from_secs(3);
/// A lease that must outlive several awaits of a test before it runs out.
const OUTLIVING_LEASE: Duration = Duration::from_secs(2);
/// What makes this test binary play UPower when the private bus starts it.
const ACTIVATED: &str = "activated_upower";

// The fake UPower: one model, served by interface objects that read it. A test changes the model
// and sends the signals UPower would.

#[derive(Debug, Clone)]
struct DeviceModel {
    kind: u32,
    present: bool,
    model: String,
    percentage: f64,
    state: u32,
    time_to_empty: i64,
    time_to_full: i64,
    icon: String,
    warning: u32,
}

impl DeviceModel {
    fn new(kind: u32, model: &str, percentage: f64, state: u32) -> Self {
        Self {
            kind,
            present: true,
            model: model.into(),
            percentage,
            state,
            time_to_empty: 0,
            time_to_full: 0,
            icon: String::new(),
            warning: 1,
        }
    }
}

#[derive(Debug, Clone)]
struct UPowerModel {
    on_battery: bool,
    /// What `EnumerateDevices` lists.
    devices: Vec<String>,
    /// Every device served, the display device's included.
    device: HashMap<String, DeviceModel>,
    /// How many `EnumerateDevices` calls are answered with an error before one is answered.
    enumerate_fails: u32,
    /// How late the next `EnumerateDevices` call is answered.
    enumerate_delay: Option<Duration>,
}

/// A laptop on battery with line power, its battery at 42 %, and a mouse at 70 %.
fn laptop() -> UPowerModel {
    let battery = DeviceModel {
        time_to_empty: 5400,
        icon: "battery-good-symbolic".into(),
        ..DeviceModel::new(2, "5B10W51867", 42.0, 2)
    };
    UPowerModel {
        on_battery: true,
        devices: vec![AC.into(), MOUSE.into(), BAT0.into()],
        enumerate_fails: 0,
        enumerate_delay: None,
        device: HashMap::from([
            (
                DISPLAY.into(),
                DeviceModel {
                    model: String::new(),
                    ..battery.clone()
                },
            ),
            (BAT0.into(), battery),
            (AC.into(), DeviceModel::new(1, "", 0.0, 0)),
            (
                MOUSE.into(),
                DeviceModel {
                    icon: "battery-good-symbolic".into(),
                    ..DeviceModel::new(5, "MX Master 3", 70.0, 2)
                },
            ),
        ]),
    }
}

fn laptop_charge() -> Charge {
    Charge {
        percentage: 42.0,
        state: ChargeState::Discharging,
        time_to_empty: Some(Duration::from_mins(90)),
        time_to_full: None,
        energy_rate: 0.0,
        energy: 0.0,
        energy_full: 0.0,
        health: 0.0,
        icon_name: "battery-good-symbolic".into(),
        warning_level: WarningLevel::None,
    }
}

fn mouse() -> Device {
    Device {
        id: DeviceId(MOUSE.into()),
        kind: DeviceKind::Mouse,
        model: "MX Master 3".into(),
        charge: Charge {
            percentage: 70.0,
            time_to_empty: None,
            ..laptop_charge()
        },
    }
}

fn laptop_batteries() -> Batteries {
    Batteries {
        on_battery: true,
        summary: Some(laptop_charge()),
        devices: vec![
            Device {
                id: DeviceId(BAT0.into()),
                kind: DeviceKind::Battery,
                model: "5B10W51867".into(),
                charge: laptop_charge(),
            },
            mouse(),
        ],
    }
}

fn path(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path.to_owned()).unwrap()
}

struct FakeManager(Arc<Mutex<UPowerModel>>);

#[zbus::interface(name = "org.freedesktop.UPower")]
impl FakeManager {
    #[zbus(property)]
    fn on_battery(&self) -> bool {
        self.0.lock().unwrap().on_battery
    }

    async fn enumerate_devices(&self) -> zbus::fdo::Result<Vec<OwnedObjectPath>> {
        let (devices, fails, delay) = {
            let mut model = self.0.lock().unwrap();
            let fails = model.enumerate_fails > 0;
            model.enumerate_fails = model.enumerate_fails.saturating_sub(1);
            let devices = model.devices.iter().map(|device| path(device)).collect();
            (devices, fails, model.enumerate_delay.take())
        };
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        if fails {
            return Err(zbus::fdo::Error::Failed("busy".into()));
        }
        Ok(devices)
    }

    fn get_display_device(&self) -> OwnedObjectPath {
        path(DISPLAY)
    }
}

struct FakeDevice {
    model: Arc<Mutex<UPowerModel>>,
    path: String,
}

impl FakeDevice {
    fn get(&self) -> DeviceModel {
        self.model.lock().unwrap().device[&self.path].clone()
    }
}

#[zbus::interface(name = "org.freedesktop.UPower.Device")]
impl FakeDevice {
    #[zbus(property, name = "Type")]
    fn kind(&self) -> u32 {
        self.get().kind
    }

    #[zbus(property)]
    fn is_present(&self) -> bool {
        self.get().present
    }

    #[zbus(property)]
    fn model(&self) -> String {
        self.get().model
    }

    #[zbus(property)]
    fn percentage(&self) -> f64 {
        self.get().percentage
    }

    #[zbus(property)]
    fn state(&self) -> u32 {
        self.get().state
    }

    #[zbus(property)]
    fn time_to_empty(&self) -> i64 {
        self.get().time_to_empty
    }

    #[zbus(property)]
    fn time_to_full(&self) -> i64 {
        self.get().time_to_full
    }

    #[zbus(property)]
    fn icon_name(&self) -> String {
        self.get().icon
    }

    #[zbus(property)]
    fn warning_level(&self) -> u32 {
        self.get().warning
    }
}

/// UPower on the private bus, as far as the service uses it.
struct FakeUPower {
    connection: Connection,
    model: Arc<Mutex<UPowerModel>>,
}

impl FakeUPower {
    /// Serves every object in `model`, then takes UPower's name.
    async fn start(address: &str, model: UPowerModel) -> Self {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        let fake = Self::serve(connection, model).await;
        fake.connection.request_name(UPOWER).await.unwrap();
        fake
    }

    async fn serve(connection: Connection, model: UPowerModel) -> Self {
        let paths: Vec<String> = model.device.keys().cloned().collect();
        let fake = Self {
            connection,
            model: Arc::new(Mutex::new(model)),
        };
        fake.at(UPOWER_PATH, FakeManager(Arc::clone(&fake.model)))
            .await;
        for path in paths {
            fake.serve_device(&path).await;
        }
        fake
    }

    fn model(&self) -> MutexGuard<'_, UPowerModel> {
        self.model.lock().unwrap()
    }

    async fn at<I: Interface>(&self, path: &str, interface: I) {
        self.connection
            .object_server()
            .at(path, interface)
            .await
            .unwrap();
    }

    async fn serve_device(&self, path: &str) {
        self.at(
            path,
            FakeDevice {
                model: Arc::clone(&self.model),
                path: path.to_owned(),
            },
        )
        .await;
    }

    /// `PropertiesChanged` for `interface` at `path`, with the values the model has now, as UPower
    /// sends them.
    async fn changed(&self, path: &str, interface: &str) {
        let values: HashMap<&str, Variant<'static>> = if interface == UPOWER {
            HashMap::from([("OnBattery", Variant::from(self.model().on_battery))])
        } else {
            let device = self.model().device[path].clone();
            HashMap::from([
                ("Type", Variant::from(device.kind)),
                ("IsPresent", Variant::from(device.present)),
                ("Model", Variant::from(device.model)),
                ("Percentage", Variant::from(device.percentage)),
                ("State", Variant::from(device.state)),
                ("TimeToEmpty", Variant::from(device.time_to_empty)),
                ("TimeToFull", Variant::from(device.time_to_full)),
                ("IconName", Variant::from(device.icon)),
                ("WarningLevel", Variant::from(device.warning)),
            ])
        };
        self.connection
            .emit_signal(
                None::<&str>,
                path,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(interface, values, Vec::<&str>::new()),
            )
            .await
            .unwrap();
    }

    async fn device_signal(&self, member: &str, device: &str) {
        self.connection
            .emit_signal(
                None::<&str>,
                UPOWER_PATH,
                UPOWER,
                member,
                &(ObjectPath::try_from(device).unwrap(),),
            )
            .await
            .unwrap();
    }

    /// Leaves the bus, as UPower does when it stops.
    async fn stop(self) {
        self.connection.close().await.unwrap();
    }
}

// The fake power profiles daemon is the shared one: served under the current name, the legacy
// one, or both, as power-profiles-daemon serves it.

/// The shared fake daemon, and the profiles set through each of its names, in order.
struct FakeProfiles {
    daemon: PowerProfiles,
    sets: mpsc::UnboundedReceiver<Set>,
}

impl FakeProfiles {
    async fn start(bus: &PrivateBus, names: Names, active: &str) -> Self {
        let (daemon, sets) = PowerProfiles::start(&bus.address, names, active)
            .await
            .unwrap();
        Self { daemon, sets }
    }

    async fn next_set(&mut self) -> Set {
        timeout(PATIENCE, self.sets.recv())
            .await
            .expect("no profile was set")
            .unwrap()
    }

    async fn assert_no_set(&mut self) {
        if let Ok(set) = timeout(QUIET, self.sets.recv()).await {
            panic!("an unexpected profile change: {set:?}");
        }
    }

    async fn stop(self) {
        self.daemon.stop().await;
    }
}

fn profiles(active: &str) -> Profiles {
    Profiles {
        active: ProfileName(active.into()),
        available: ["power-saver", "balanced", "performance"]
            .map(|name| ProfileName(name.into()))
            .to_vec(),
        performance_degraded: None,
    }
}

type Running = atria_test_support::Running<Power>;

fn start(bus: &PrivateBus) -> Running {
    start_with(bus, None)
}

/// A service that keeps its lease in `leases`, as a shell does in the state directory.
fn start_with(bus: &PrivateBus, leases: Option<&TempDir>) -> Running {
    Running::start(Backends {
        system_bus: bus.address.clone(),
        leases: leases.map(|dir| dir.path().join("leases")),
    })
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// The state the service published last.
fn state(running: &Running) -> PowerState {
    (*running.snapshot.borrow().value).clone()
}

/// What the windows do: place `PowerBatteryAlert` with these levels.
fn alerting(levels: &[f64]) -> DemandOf<Power> {
    Demand::default().place(PowerBatteryAlert {
        levels: levels.to_vec(),
    })
}

/// The level of the next `power-battery-low` event.
async fn next_low(running: &mut Running) -> f64 {
    running.event::<BatteryLow>().await.level
}

async fn assert_stays_available(running: &mut Running) {
    if let Ok(changed) = timeout(QUIET, running.availability.changed()).await {
        changed.unwrap();
        panic!(
            "left the available state: {:?}",
            running.availability.borrow().clone()
        );
    }
}

#[tokio::test]
async fn the_state_is_published_before_the_service_is_available() {
    local(async {
        let bus = PrivateBus::start();
        let _upower = FakeUPower::start(&bus.address, laptop()).await;
        let _profiles = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);

        running.reach(&Availability::Available).await;
        let shown = state(&running);
        assert_eq!(shown.batteries, Some(laptop_batteries()));
        assert_eq!(shown.profiles, Some(profiles("balanced")));
        running.shutdown().await;
    })
    .await;
}

/// Sets the charge of the display device and the battery, as UPower signals it.
async fn discharge_to(upower: &FakeUPower, percentage: f64, state: u32) {
    {
        let mut model = upower.model();
        for device in [DISPLAY, BAT0] {
            let battery = model.device.get_mut(device).unwrap();
            battery.percentage = percentage;
            battery.state = state;
        }
    }
    upower.changed(DISPLAY, DEVICE).await;
    upower.changed(BAT0, DEVICE).await;
}

#[tokio::test]
async fn a_battery_falling_below_a_wanted_level_is_one_event() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.mailbox.demand(alerting(&[0.2, 0.1]));
        running.reach(&Availability::Available).await;
        // the laptop's battery is at 42 %: nothing to warn about yet

        let reads = |percentage: f64| {
            move |state: &PowerState| {
                let summary = state.batteries.as_ref().and_then(|b| b.summary.as_ref());
                summary.map(|summary| summary.percentage) == Some(percentage)
            }
        };
        discharge_to(&upower, 30.0, 2).await;
        until(&mut running.snapshot, |state| reads(30.0)(state)).await;
        // above the levels
        running.no_event().await;

        discharge_to(&upower, 15.0, 2).await;
        assert_eq!(next_low(&mut running).await, 0.2);

        discharge_to(&upower, 14.0, 2).await;
        until(&mut running.snapshot, |state| reads(14.0)(state)).await;
        // staying below
        running.no_event().await;

        discharge_to(&upower, 8.0, 2).await;
        assert_eq!(next_low(&mut running).await, 0.1);

        // charging re-arms
        discharge_to(&upower, 8.0, 1).await;
        until(&mut running.snapshot, |state| {
            state
                .batteries
                .as_ref()
                .and_then(|b| b.summary.as_ref())
                .map(|s| s.state)
                == Some(ChargeState::Charging)
        })
        .await;
        discharge_to(&upower, 7.0, 2).await;
        assert_eq!(next_low(&mut running).await, 0.1);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_charge_that_wobbles_around_a_level_is_one_event() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.mailbox.demand(alerting(&[0.2]));
        running.reach(&Availability::Available).await;

        discharge_to(&upower, 19.8, 2).await;
        assert_eq!(next_low(&mut running).await, 0.2);
        for percentage in [20.1, 19.9, 20.1, 19.9] {
            discharge_to(&upower, percentage, 2).await;
            until(&mut running.snapshot, |state| {
                state
                    .batteries
                    .as_ref()
                    .and_then(|b| b.summary.as_ref())
                    .map(|s| s.percentage)
                    == Some(percentage)
            })
            .await;
        }
        // one crossing, one warning
        running.no_event().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn levels_are_wanted_only_while_an_element_is_placed() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        discharge_to(&upower, 15.0, 2).await;
        until(&mut running.snapshot, |state| {
            state
                .batteries
                .as_ref()
                .and_then(|b| b.summary.as_ref())
                .map(|s| s.percentage)
                == Some(15.0)
        })
        .await;
        // nothing placed
        running.no_event().await;

        // a level first wanted finds the battery already below it
        running.mailbox.demand(alerting(&[0.2]));
        assert_eq!(next_low(&mut running).await, 0.2);

        // the element goes and comes back: the level is wanted anew
        running.mailbox.demand(DemandOf::<Power>::default());
        running.no_event().await;
        running.mailbox.demand(alerting(&[0.2]));
        assert_eq!(next_low(&mut running).await, 0.2);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_wanted_levels_still_warn_after_the_daemon_left_and_returned() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        // the laptop's battery is at 42 %
        running.mailbox.demand(alerting(&[0.5]));
        running.reach(&Availability::Available).await;
        assert_eq!(next_low(&mut running).await, 0.5);

        upower.stop().await;
        running
            .reach(&Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                detail: "UPower and the power profiles daemon left the system bus".into(),
            })
            .await;
        let _upower = FakeUPower::start(&bus.address, laptop()).await;
        running.reach(&Availability::Available).await;
        assert_eq!(next_low(&mut running).await, 0.5);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn start_warns_about_nothing_the_held_alert_does() {
    local(async {
        let bus = PrivateBus::start();
        let mut model = laptop();
        for device in [DISPLAY, BAT0] {
            let battery = model.device.get_mut(device).unwrap();
            battery.percentage = 15.0;
            battery.state = 2;
        }
        let upower = FakeUPower::start(&bus.address, model).await;
        let alert = PowerBatteryAlert { levels: vec![0.2] };
        let mut ctx = Ctx::<Power>::detached();
        ctx.set_needs(&Needs::default().place(alert));
        let backends = Backends {
            system_bus: bus.address.clone(),
            leases: None,
        };
        Power::start(&backends, &mut ctx).await.unwrap();
        assert_eq!(ctx.emitted::<BatteryLow>().count(), 0);
        upower.stop().await;
    })
    .await;
}

#[tokio::test]
async fn changes_are_read_again_from_upower() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        {
            let mut model = upower.model();
            for device in [DISPLAY, BAT0] {
                let battery = model.device.get_mut(device).unwrap();
                battery.percentage = 9.0;
                battery.warning = 3;
                battery.icon = "battery-caution-symbolic".into();
            }
        }
        upower.changed(DISPLAY, DEVICE).await;
        upower.changed(BAT0, DEVICE).await;
        let state = until(&mut running.snapshot, |state| {
            let batteries = state.batteries.as_ref().unwrap();
            batteries.summary.as_ref().map(|summary| summary.percentage) == Some(9.0)
                && batteries
                    .devices
                    .first()
                    .map(|battery| battery.charge.percentage)
                    == Some(9.0)
        })
        .await;
        let summary = state.batteries.clone().unwrap().summary.unwrap();
        assert_eq!(summary.warning_level, WarningLevel::Low);
        assert_eq!(summary.icon_name, "battery-caution-symbolic");

        {
            let mut model = upower.model();
            model.on_battery = false;
            for device in [DISPLAY, BAT0] {
                let battery = model.device.get_mut(device).unwrap();
                battery.state = 1;
                battery.time_to_empty = 0;
                battery.time_to_full = 3600;
            }
        }
        upower.changed(UPOWER_PATH, UPOWER).await;
        upower.changed(DISPLAY, DEVICE).await;
        let state = until(&mut running.snapshot, |state| {
            let batteries = state.batteries.as_ref().unwrap();
            !batteries.on_battery
                && batteries.summary.as_ref().unwrap().state == ChargeState::Charging
        })
        .await;
        let summary = state.batteries.clone().unwrap().summary.unwrap();
        assert_eq!(summary.time_to_full, Some(Duration::from_hours(1)));
        assert_eq!(summary.time_to_empty, None);
        running.shutdown().await;
    })
    .await;
}

/// Counts the `GetAll` calls made on the bus: a monitor sees every call, in the bus's order.
struct Monitor {
    stream: MessageStream,
    _connection: Connection,
}

impl Monitor {
    async fn start(address: &str) -> Self {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Monitoring"),
                "BecomeMonitor",
                &(vec!["type='method_call',member='GetAll'"], 0_u32),
            )
            .await
            .unwrap();
        Self {
            stream: MessageStream::from(&connection),
            _connection: connection,
        }
    }

    /// The `GetAll` calls since the last count. A `GetAll` to the bus itself, sent from `probe`
    /// after them, comes after them in the monitor too, so waiting for it waits for all of them.
    async fn get_alls(&mut self, probe: &Connection) -> usize {
        probe
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &("org.atria.Marker",),
            )
            .await
            // the bus has no such interface, and says so: the call is only a marker
            .unwrap_err();
        let mut count = 0;
        timeout(PATIENCE, async {
            loop {
                let message = next(&mut self.stream).await.unwrap().unwrap();
                let for_the_bus = message
                    .header()
                    .destination()
                    .is_some_and(|destination| destination.as_str() == "org.freedesktop.DBus");
                if for_the_bus {
                    return;
                }
                // the bus's own signals and replies to the monitor reach it too
                if message.message_type() != Type::MethodCall {
                    continue;
                }
                count += 1;
            }
        })
        .await
        .expect("the monitor saw the marker");
        count
    }
}

#[tokio::test]
async fn a_battery_change_reaches_the_state_without_a_get_all() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut monitor = Monitor::start(&bus.address).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        // the manager, the display device and the three devices, once each
        assert_eq!(monitor.get_alls(&upower.connection).await, 5);

        for percentage in [30_u8, 20, 9] {
            upower.model().device.get_mut(BAT0).unwrap().percentage = f64::from(percentage);
            upower.changed(BAT0, DEVICE).await;
            until(&mut running.snapshot, |state| {
                let battery = &state.batteries.as_ref().unwrap().devices[0];
                battery.charge.percentage.to_bits() == f64::from(percentage).to_bits()
            })
            .await;
        }
        assert_eq!(monitor.get_alls(&upower.connection).await, 0);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn devices_added_and_removed_come_and_go() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        upower
            .model()
            .device
            .insert(KEYBOARD.into(), DeviceModel::new(6, "MX Keys", 15.0, 2));
        upower.serve_device(KEYBOARD).await;
        upower.model().devices.push(KEYBOARD.into());
        upower.device_signal("DeviceAdded", KEYBOARD).await;
        let state = until(&mut running.snapshot, |state| {
            state.batteries.as_ref().unwrap().devices.len() == 3
        })
        .await;
        let ids: Vec<DeviceId> = state
            .batteries
            .clone()
            .unwrap()
            .devices
            .into_iter()
            .map(|device| device.id)
            .collect();
        assert_eq!(ids, [BAT0, KEYBOARD, MOUSE].map(|id| DeviceId(id.into())));

        upower.model().devices.retain(|device| device != MOUSE);
        upower.device_signal("DeviceRemoved", MOUSE).await;
        let state = until(&mut running.snapshot, |state| {
            state.batteries.as_ref().unwrap().devices.len() == 2
        })
        .await;
        assert!(
            !state
                .batteries
                .clone()
                .unwrap()
                .devices
                .iter()
                .any(|device| device.id.0 == MOUSE)
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_profile_is_set_through_the_current_name_and_read_back() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetProfile {
            profile: "performance".into(),
        });
        assert_eq!(
            fake.next_set().await,
            Set {
                name: PROFILES,
                profile: "performance".into()
            }
        );
        until(&mut running.snapshot, |state| {
            state.profiles == Some(profiles("performance"))
        })
        .await;

        running.mailbox.act(SetProfile {
            profile: "turbo".into(),
        });
        fake.assert_no_set().await;

        fake.daemon.set_degraded("lap-detected").await;
        let state = until(&mut running.snapshot, |state| {
            state
                .profiles
                .as_ref()
                .is_some_and(|profiles| profiles.performance_degraded.is_some())
        })
        .await;
        assert_eq!(
            state
                .profiles
                .clone()
                .unwrap()
                .performance_degraded
                .as_deref(),
            Some("lap-detected")
        );
        running.shutdown().await;
    })
    .await;
}

/// How late a slow profile write is answered: longer than any wait for what it mustn't hold up.
const SLOW: Duration = Duration::from_millis(1500);

#[tokio::test]
async fn a_battery_change_is_served_while_a_profile_write_waits_for_the_daemon() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        fake.daemon.slow_sets(1, SLOW).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetProfile {
            profile: "performance".into(),
        });
        assert_eq!(fake.next_set().await, set("performance"));
        // the daemon is still answering: UPower's change is in the state well before it
        discharge_to(&upower, 9.0, 2).await;
        timeout(
            SLOW / 3,
            until(&mut running.snapshot, |state| {
                state
                    .batteries
                    .as_ref()
                    .and_then(|batteries| batteries.summary.as_ref())
                    .map(|summary| summary.percentage)
                    == Some(9.0)
            }),
        )
        .await
        .expect("a signal waited for the write");
        until(&mut running.snapshot, |state| {
            state.profiles == Some(profiles("performance"))
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn two_profile_writes_end_at_the_second_when_the_first_is_slow() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        fake.daemon.slow_sets(1, Duration::from_millis(600)).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetProfile {
            profile: "performance".into(),
        });
        assert_eq!(fake.next_set().await, set("performance"));
        running.mailbox.act(SetProfile {
            profile: "power-saver".into(),
        });
        // the second reaches the daemon after the first's answer, not before it
        fake.assert_no_set().await;
        assert_eq!(fake.next_set().await, set("power-saver"));
        until(&mut running.snapshot, |state| {
            state.profiles == Some(profiles("power-saver"))
        })
        .await;
        assert_eq!(fake.daemon.active(), "power-saver");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn of_several_profile_writes_waiting_for_a_slow_one_only_the_last_is_sent() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        fake.daemon.slow_sets(1, Duration::from_millis(600)).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(SetProfile {
            profile: "performance".into(),
        });
        assert_eq!(fake.next_set().await, set("performance"));
        for profile in ["power-saver", "balanced"] {
            running.mailbox.act(SetProfile {
                profile: profile.into(),
            });
        }
        // the one in between is replaced by the last, which waits for the first's answer
        assert_eq!(fake.next_set().await, set("balanced"));
        fake.assert_no_set().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_device_list_that_failed_is_asked_again_at_the_next_change() {
    local(async {
        let bus = PrivateBus::start();
        let mut model = laptop();
        model.enumerate_fails = 1;
        let upower = FakeUPower::start(&bus.address, model).await;
        let _fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        assert_eq!(state(&running).batteries, None, "no list yet");
        assert_eq!(state(&running).profiles, Some(profiles("balanced")));

        upower.model().device.get_mut(DISPLAY).unwrap().percentage = 41.0;
        upower.changed(DISPLAY, DEVICE).await;
        until(&mut running.snapshot, |state| state.batteries.is_some()).await;
        running.shutdown().await;
    })
    .await;
}

/// UPower takes longer than the bus's 5 s to list its devices: the list is left out, the run
/// goes on with what it has, and the batteries come when the next change asks again.
#[tokio::test]
async fn a_daemon_slower_than_the_timeout_is_left_out_and_the_run_goes_on() {
    local(async {
        let bus = PrivateBus::start();
        let mut model = laptop();
        model.enumerate_delay = Some(Duration::from_secs(6));
        let upower = FakeUPower::start(&bus.address, model).await;
        let _fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        assert_eq!(state(&running).batteries, None, "the list timed out");
        assert_eq!(state(&running).profiles, Some(profiles("balanced")));
        assert_stays_available(&mut running).await;

        upower.model().device.get_mut(DISPLAY).unwrap().percentage = 41.0;
        upower.changed(DISPLAY, DEVICE).await;
        until(&mut running.snapshot, |state| state.batteries.is_some()).await;
        assert_eq!(state(&running).profiles, Some(profiles("balanced")));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_release_after_a_lease_that_is_still_being_written_restores_the_profile() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        fake.daemon.slow_sets(1, Duration::from_millis(600)).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(lease("performance", None));
        running.mailbox.act(ReleaseProfile);
        assert_eq!(fake.next_set().await, set("performance"));
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut running.snapshot, |state| {
            state.profiles == Some(profiles("balanced")) && state.profile_lease.is_none()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

fn lease(profile: &str, duration: Option<Duration>) -> LeaseProfile {
    LeaseProfile {
        profile: profile.into(),
        duration: duration.unwrap_or_default(),
    }
}

fn set(profile: &str) -> Set {
    Set {
        name: PROFILES,
        profile: profile.into(),
    }
}

fn saved(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("leases/power-profile.json")
}

#[tokio::test]
async fn a_released_lease_puts_back_the_profile_it_found() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let dir = TempDir::new().unwrap();
        let mut running = start_with(&bus, Some(&dir));
        running.reach(&Availability::Available).await;

        running.mailbox.act(lease("performance", None));
        assert_eq!(fake.next_set().await, set("performance"));
        let state = until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;
        assert_eq!(state.profile_lease.unwrap().ends_at, None);
        assert!(saved(&dir).exists());

        running.mailbox.act(ReleaseProfile);
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut running.snapshot, |state| state.profile_lease.is_none()).await;
        assert!(!saved(&dir).exists());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_with_a_duration_ends_by_itself() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(lease("power-saver", Some(SHORT_LEASE)));
        assert_eq!(fake.next_set().await, set("power-saver"));
        let state = until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;
        assert!(state.profile_lease.unwrap().ends_at.is_some());
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut running.snapshot, |state| state.profile_lease.is_none()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_release_while_the_daemon_is_away_takes_effect_when_it_returns() {
    local(async {
        let bus = PrivateBus::start();
        let _upower = FakeUPower::start(&bus.address, laptop()).await;
        let fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let dir = TempDir::new().unwrap();
        let mut running = start_with(&bus, Some(&dir));
        running.reach(&Availability::Available).await;
        let mut fake = fake;
        running.mailbox.act(lease("performance", None));
        assert_eq!(fake.next_set().await, set("performance"));
        until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;

        fake.stop().await;
        until(&mut running.snapshot, |state| state.profiles.is_none()).await;
        running.mailbox.act(ReleaseProfile);
        until(&mut running.snapshot, |state| {
            state
                .profile_lease
                .is_some_and(|held| held.ends_at.is_some())
        })
        .await;

        let mut fake = FakeProfiles::start(&bus, Names::Both, "performance").await;
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut running.snapshot, |state| state.profile_lease.is_none()).await;
        assert!(!saved(&dir).exists());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_that_runs_out_while_the_daemon_is_away_ends_when_it_returns() {
    local(async {
        let bus = PrivateBus::start();
        let _upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        running
            .mailbox
            .act(lease("performance", Some(OUTLIVING_LEASE)));
        assert_eq!(fake.next_set().await, set("performance"));
        let leased = until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;

        fake.stop().await;
        until(&mut running.snapshot, |state| state.profiles.is_none()).await;
        past(leased.profile_lease.unwrap().ends_at.unwrap()).await;
        assert_stays_available(&mut running).await;

        let mut fake = FakeProfiles::start(&bus, Names::Both, "performance").await;
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut running.snapshot, |state| state.profile_lease.is_none()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_profile_changed_by_someone_else_is_left_alone() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let dir = TempDir::new().unwrap();
        let mut running = start_with(&bus, Some(&dir));
        running.reach(&Availability::Available).await;
        running.mailbox.act(lease("performance", Some(LONG_LEASE)));
        assert_eq!(fake.next_set().await, set("performance"));
        until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;

        // the user picks another profile in the system's own settings
        fake.daemon.set_active("power-saver").await;
        until(&mut running.snapshot, |state| state.profile_lease.is_none()).await;
        assert!(!saved(&dir).exists());

        // the end that was due writes nothing
        fake.assert_no_set().await;
        tokio::time::sleep(LONG_LEASE).await;
        fake.assert_no_set().await;
        running.mailbox.act(ReleaseProfile);
        fake.assert_no_set().await;
        assert_eq!(fake.daemon.active(), "power-saver");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn setting_the_profile_ends_the_lease_without_restoring() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        running.mailbox.act(lease("performance", None));
        assert_eq!(fake.next_set().await, set("performance"));
        until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;

        running.mailbox.act(SetProfile {
            profile: "performance".into(),
        });
        assert_eq!(fake.next_set().await, set("performance"));
        until(&mut running.snapshot, |state| state.profile_lease.is_none()).await;
        running.mailbox.act(ReleaseProfile);
        fake.assert_no_set().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_second_lease_goes_back_to_what_the_first_found() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        running.mailbox.act(lease("performance", None));
        assert_eq!(fake.next_set().await, set("performance"));
        running.mailbox.act(lease("power-saver", None));
        assert_eq!(fake.next_set().await, set("power-saver"));
        until(&mut running.snapshot, |state| state.profile_lease.is_some()).await;

        running.mailbox.act(ReleaseProfile);
        assert_eq!(fake.next_set().await, set("balanced"));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_survives_a_restart_and_is_resumed() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let dir = TempDir::new().unwrap();
        let mut first = start_with(&bus, Some(&dir));
        first.reach(&Availability::Available).await;
        first
            .mailbox
            .act(lease("performance", Some(Duration::from_hours(1))));
        assert_eq!(fake.next_set().await, set("performance"));
        until(&mut first.snapshot, |state| state.profile_lease.is_some()).await;
        // the shell goes away without releasing: a crash, or a restart
        first.shutdown().await;
        assert!(saved(&dir).exists());

        let mut second = start_with(&bus, Some(&dir));
        second.reach(&Availability::Available).await;
        let state = until(&mut second.snapshot, |state| state.profile_lease.is_some()).await;
        assert!(state.profile_lease.unwrap().ends_at.is_some());
        second.mailbox.act(ReleaseProfile);
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut second.snapshot, |state| state.profile_lease.is_none()).await;
        assert!(!saved(&dir).exists());
        second.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_that_ran_out_while_the_shell_was_down_ends_at_the_start() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let dir = TempDir::new().unwrap();
        let mut first = start_with(&bus, Some(&dir));
        first.reach(&Availability::Available).await;
        first
            .mailbox
            .act(lease("performance", Some(OUTLIVING_LEASE)));
        assert_eq!(fake.next_set().await, set("performance"));
        let leased = until(&mut first.snapshot, |state| state.profile_lease.is_some()).await;
        first.shutdown().await;
        let ends_at = leased.profile_lease.unwrap().ends_at.unwrap();
        assert!(
            SystemTime::now() < ends_at,
            "the lease ended before the stop"
        );
        past(ends_at).await;

        let mut second = start_with(&bus, Some(&dir));
        assert_eq!(fake.next_set().await, set("balanced"));
        until(&mut second.snapshot, |state| state.profile_lease.is_none()).await;
        second.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_whose_profile_was_changed_meanwhile_is_dropped_at_the_start() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let dir = TempDir::new().unwrap();
        let mut first = start_with(&bus, Some(&dir));
        first.reach(&Availability::Available).await;
        first.mailbox.act(lease("performance", None));
        assert_eq!(fake.next_set().await, set("performance"));
        until(&mut first.snapshot, |state| state.profile_lease.is_some()).await;
        first.shutdown().await;
        fake.daemon.set_active("power-saver").await;

        let mut second = start_with(&bus, Some(&dir));
        second.reach(&Availability::Available).await;
        until(&mut second.snapshot, |state| {
            state.profiles == Some(profiles("power-saver"))
        })
        .await;
        assert_eq!(state(&second).profile_lease, None);
        fake.assert_no_set().await;
        assert!(!saved(&dir).exists());
        second.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_without_a_daemon_that_offers_the_profile_is_dropped() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        running.mailbox.act(lease("turbo", None));
        fake.assert_no_set().await;
        assert_eq!(state(&running).profile_lease, None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_daemon_with_only_the_legacy_name_is_followed() {
    local(async {
        let bus = PrivateBus::start();
        let mut fake = FakeProfiles::start(&bus, Names::Legacy, "balanced").await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        let shown = state(&running);
        assert_eq!(shown.batteries, None);
        assert_eq!(shown.profiles, Some(profiles("balanced")));

        running.mailbox.act(SetProfile {
            profile: "power-saver".into(),
        });
        assert_eq!(
            fake.next_set().await,
            Set {
                name: LEGACY,
                profile: "power-saver".into()
            }
        );
        until(&mut running.snapshot, |state| {
            state.profiles == Some(profiles("power-saver"))
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn either_daemon_comes_and_goes_without_the_other_noticing() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        assert_eq!(state(&running).profiles, None);

        let fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        until(&mut running.snapshot, |state| {
            state.profiles == Some(profiles("balanced"))
        })
        .await;
        fake.stop().await;
        until(&mut running.snapshot, |state| state.profiles.is_none()).await;
        assert_stays_available(&mut running).await;
        assert_eq!(state(&running).batteries, Some(laptop_batteries()));

        let _fake = FakeProfiles::start(&bus, Names::Both, "balanced").await;
        until(&mut running.snapshot, |state| state.profiles.is_some()).await;
        upower.stop().await;
        until(&mut running.snapshot, |state| state.batteries.is_none()).await;
        assert_stays_available(&mut running).await;

        let mut model = laptop();
        model.on_battery = false;
        let _upower = FakeUPower::start(&bus.address, model).await;
        let state = until(&mut running.snapshot, |state| {
            state
                .batteries
                .as_ref()
                .is_some_and(|batteries| !batteries.on_battery)
        })
        .await;
        assert_eq!(state.profiles, Some(profiles("balanced")));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_either_daemon_the_service_waits_for_one() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        running
            .reach(&Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                detail: "neither UPower nor a power profiles daemon is running".into(),
            })
            .await;
        assert!(
            timeout(QUIET, running.availability.changed())
                .await
                .is_err(),
            "restarted without a daemon: {:?}",
            running.availability.borrow().clone()
        );

        let _fake = FakeProfiles::start(&bus, Names::Legacy, "balanced").await;
        running.reach(&Availability::Available).await;
        assert_eq!(state(&running).profiles, Some(profiles("balanced")));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_last_daemon_leaving_makes_the_service_unavailable_until_one_returns() {
    local(async {
        let bus = PrivateBus::start();
        let upower = FakeUPower::start(&bus.address, laptop()).await;
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;

        upower.stop().await;
        running
            .reach(&Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                detail: "UPower and the power profiles daemon left the system bus".into(),
            })
            .await;

        let _upower = FakeUPower::start(&bus.address, laptop()).await;
        running.reach(&Availability::Available).await;
        assert_eq!(
            state(&running),
            PowerState {
                batteries: Some(laptop_batteries()),
                profiles: None,
                profile_lease: None,
            }
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn upower_is_started_through_d_bus_activation() {
    local(async {
        let me = std::env::current_exe().unwrap();
        // the bus starts it without a stdout, which the test harness writes to
        let bus = PrivateBus::with_services(&[(
            UPOWER,
            format!(
                "/bin/sh -c 'exec \"$0\" --exact {ACTIVATED} --ignored >/dev/null 2>&1' {}",
                me.display()
            ),
        )]);
        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        assert_eq!(
            state(&running),
            PowerState {
                batteries: Some(laptop_batteries()),
                profiles: None,
                profile_lease: None,
            }
        );
        running.shutdown().await;
    })
    .await;
}

/// UPower as the private bus starts it for the activation test, in a process of its own: this
/// test binary, run for this test alone. It serves a laptop until the bus goes away. Run any other
/// way, it ends at once.
#[tokio::test]
#[ignore = "manual: the private bus runs it, to play an activated UPower"]
async fn activated_upower() {
    let Ok(address) = std::env::var("DBUS_STARTER_ADDRESS") else {
        return;
    };
    let upower = FakeUPower::start(&address, laptop()).await;
    let mut messages = MessageStream::from(&upower.connection);
    // the bus closing the connection ends the stream; an hour ends a fake left behind
    timeout(Duration::from_hours(1), async {
        while next(&mut messages).await.is_some() {}
    })
    .await
    .unwrap_or_default();
}

async fn next(stream: &mut MessageStream) -> Option<zbus::Result<zbus::Message>> {
    std::future::poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

#[test]
fn what_the_windows_place_is_the_services_demand() {
    use atria_core::definition::{Demanded, Service as _, Value};

    let definition = Power::definition();
    let mut demanded = Demanded::default();
    demanded.call(
        "Power",
        "activity-power-battery-alert",
        vec![Value::List(vec![Value::from(0.2), Value::from(0.1)])],
        1.0,
    );
    demanded.call(
        "Power",
        "activity-power-battery-alert",
        vec![Value::List(vec![Value::from(0.1), Value::from(0.05)])],
        1.0,
    );
    let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert_eq!(
        demand
            .placed::<PowerBatteryAlert>()
            .map(|alert| alert.levels.clone()),
        Some(vec![0.2, 0.1, 0.05]),
        "the union of the elements' levels"
    );
    assert_eq!(
        definition.demand(&Demanded::default(), &mut |_| {}),
        Demand::default()
    );
}
