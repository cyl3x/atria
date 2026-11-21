//! The backlight service on the actor runtime, against a fake sysfs tree whose uevents the test
//! sends: the state it publishes, changes, devices coming and going, how each failure recovers,
//! and writes through a fake logind on a private bus. Each test runs on a `LocalSet`, where actors
//! run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::fs;
use std::ops::Deref;
use std::time::Duration;

use atria_backlight::{
    Backends, Backlight, BacklightState, BacklightView, Device, DeviceName, KeyboardChanged,
    ScreenChanged, SetBrightness, StepBrightness, Uevents,
};
use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf};
use atria_headless_fakes::backlight::Sysfs;
use atria_headless_fakes::logind::Logind;
use atria_test_support::{PrivateBus, until};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::{Instant, sleep, timeout};

/// The supervisor's first backoff.
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
/// A wait that should end fails instead of hanging: at once in virtual time, after a minute in
/// real time.
const PATIENCE: Duration = Duration::from_secs(60);
const A_DAY: Duration = Duration::from_hours(24);

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// A backlight class directory in a directory of its own, and the kernel's part.
struct FakeSysfs {
    dir: TempDir,
    sysfs: Sysfs,
    /// The leds class directory, which sends its uevents to the same socket.
    leds: Sysfs,
}

impl Deref for FakeSysfs {
    type Target = Sysfs;

    fn deref(&self) -> &Sysfs {
        &self.sysfs
    }
}

impl FakeSysfs {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let sysfs = Sysfs::at(
            dir.path().join("backlight"),
            dir.path().join("uevents.sock"),
        )
        .unwrap();
        sysfs.reset().unwrap();
        let leds = Sysfs::leds(dir.path().join("leds"), dir.path().join("uevents.sock")).unwrap();
        leds.reset().unwrap();
        Self { dir, sysfs, leds }
    }

    fn backends(&self) -> Backends {
        Backends {
            sysfs: self.root().to_owned(),
            leds: self.leds.root().to_owned(),
            uevents: Uevents::Socket(self.uevents().to_owned()),
            // nothing listens there: writes fail without reaching any bus
            system_bus: format!("unix:path={}", self.dir.path().join("no-bus").display()),
        }
    }
}

type Running = atria_test_support::Running<Backlight>;

/// Waits until the service is unavailable and returns the error behind it.
async fn reach_unavailable(running: &mut Running) -> String {
    match running.until_unavailable().await {
        Availability::Unavailable { detail, .. } => detail,
        other => panic!("not unavailable: {other:?}"),
    }
}

fn start(backends: Backends) -> Running {
    Running::start(backends)
}

async fn assert_no_restart(running: &mut Running) {
    assert!(
        timeout(A_DAY, running.availability.changed())
            .await
            .is_err(),
        "restarted: {:?}",
        running.availability.borrow()
    );
}

async fn assert_unchanged(running: &mut Running) {
    // marks the current state seen
    running.snapshot.borrow_and_update();
    assert!(
        timeout(A_DAY, running.snapshot.changed()).await.is_err(),
        "changed: {:?}",
        running.snapshot.borrow().devices
    );
}

fn device(name: &str, brightness: u32, max: u32) -> Device {
    Device {
        name: DeviceName(name.into()),
        brightness,
        max: max.try_into().unwrap(),
    }
}

fn names(state: &BacklightState) -> Vec<&str> {
    state
        .devices
        .iter()
        .map(|device| device.name.0.as_str())
        .collect()
}

fn devices(running: &Running) -> Vec<Device> {
    running.snapshot.borrow().devices.clone()
}

/// Waits until the first device has `brightness`.
async fn until_brightness(running: &mut Running, brightness: u32) -> BacklightState {
    let snapshot = until(&mut running.snapshot, |state| {
        state.devices.first().map(|device| device.brightness) == Some(brightness)
    })
    .await;
    (*snapshot.value).clone()
}

#[tokio::test(start_paused = true)]
async fn the_devices_are_published_before_the_service_is_available() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());

        running.reach(&Availability::Available).await;
        assert_eq!(devices(&running), [device("intel_backlight", 200, 400)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_preferred_device_comes_first() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        fake.create("acpi_video0", "firmware", 3, 7).unwrap();
        fake.create("thinkpad_screen", "platform", 10, 15).unwrap();
        let mut running = start(fake.backends());

        running.reach(&Availability::Available).await;
        let state = (*running.snapshot.borrow().value).clone();
        assert_eq!(
            names(&state),
            ["acpi_video0", "thinkpad_screen", "intel_backlight"]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_change_uevent_reads_the_brightness_again() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        fake.set("intel_backlight", 120).unwrap();
        let state = until_brightness(&mut running, 120).await;
        assert_eq!(state.devices, [device("intel_backlight", 120, 400)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_changed_brightness_is_an_event_and_the_first_state_is_not() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;
        running.no_event().await;

        fake.set("intel_backlight", 100).unwrap();
        until_brightness(&mut running, 100).await;
        let changed = running.event::<ScreenChanged>().await;
        assert_eq!(
            changed,
            ScreenChanged {
                id: "intel_backlight".into(),
                brightness: 0.25
            }
        );

        // the same value again changes nothing
        fake.uevent("change", "intel_backlight", "backlight")
            .unwrap();
        assert_unchanged(&mut running).await;
        running.no_event().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_device_that_appears_or_goes_is_no_event() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        fake.add("acpi_video0", "firmware", 3, 7).unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 2).await;
        fake.remove("acpi_video0").unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 1).await;
        running.no_event().await;

        // each device on its own
        fake.add("acpi_video0", "firmware", 3, 7).unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 2).await;
        fake.set("acpi_video0", 5).unwrap();
        until_brightness(&mut running, 5).await;
        assert_eq!(
            running.event::<ScreenChanged>().await,
            ScreenChanged {
                id: "acpi_video0".into(),
                brightness: 5.0 / 7.0
            }
        );
        running.no_event().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_screen_that_comes_back_sends_an_event_only_for_a_change_after_it_appeared() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;
        fake.remove("intel_backlight").unwrap();
        until(&mut running.snapshot, |state| state.devices.is_empty()).await;

        // the brightness differs from the one published before it went
        fake.create("intel_backlight", "raw", 300, 400).unwrap();
        fake.uevent("add", "intel_backlight", "backlight").unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 1).await;
        running.no_event().await;

        fake.set("intel_backlight", 40).unwrap();
        until_brightness(&mut running, 40).await;
        running.event::<ScreenChanged>().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn uevents_of_other_subsystems_read_nothing() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        fake.write("intel_backlight", 120).unwrap();
        fake.uevent("add", "veth0", "net").unwrap();
        assert_unchanged(&mut running).await;

        // the change waits for the next backlight uevent
        fake.uevent("change", "intel_backlight", "backlight")
            .unwrap();
        until_brightness(&mut running, 120).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_device_added_later_joins_the_state() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        fake.add("acpi_video0", "firmware", 3, 7).unwrap();
        let state = until(&mut running.snapshot, |state| state.devices.len() == 2).await;
        assert_eq!(names(&state), ["acpi_video0", "intel_backlight"]);
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn no_device_is_available_and_empty_until_one_is_added() {
    local(async {
        let fake = FakeSysfs::new();
        let mut running = start(fake.backends());

        running.reach(&Availability::Available).await;
        assert_eq!(devices(&running), []);
        assert_no_restart(&mut running).await;

        fake.add("amdgpu_bl0", "raw", 80, 255).unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 1).await;
        assert_eq!(devices(&running), [device("amdgpu_bl0", 80, 255)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_missing_directory_is_available_and_empty_until_a_device_is_added() {
    local(async {
        let fake = FakeSysfs::new();
        fs::remove_dir(fake.root()).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;
        assert_eq!(devices(&running), []);
        assert_no_restart(&mut running).await;

        fs::create_dir(fake.root()).unwrap();
        fake.add("intel_backlight", "raw", 200, 400).unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 1).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_last_device_removed_leaves_the_service_available_and_empty_until_one_returns() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        fake.remove("intel_backlight").unwrap();
        until(&mut running.snapshot, |state| state.devices.is_empty()).await;
        assert_no_restart(&mut running).await;

        fake.add("intel_backlight", "raw", 300, 400).unwrap();
        until(&mut running.snapshot, |state| state.devices.len() == 1).await;
        assert_eq!(devices(&running), [device("intel_backlight", 300, 400)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_monitor_that_cant_open_is_retried_after_the_backoff() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut backends = fake.backends();
        let missing = fake.dir.path().join("not-yet");
        backends.uevents = Uevents::Socket(missing.join("uevents.sock"));
        let mut running = start(backends);

        let reason = reach_unavailable(&mut running).await;
        assert!(
            reason.starts_with("opening the uevent monitor: "),
            "{reason}"
        );
        let failed = Instant::now();
        fs::create_dir(&missing).unwrap();
        running.reach(&Availability::Available).await;
        assert_eq!(failed.elapsed(), INITIAL_BACKOFF);
        running.shutdown().await;
    })
    .await;
}

fn set(device: &str, brightness: f64) -> SetBrightness {
    SetBrightness {
        device_id: device.into(),
        brightness,
    }
}

fn step(device: &str, steps: i32) -> StepBrightness {
    StepBrightness {
        device_id: device.into(),
        steps,
    }
}

#[tokio::test(start_paused = true)]
async fn writes_that_cant_happen_are_dropped_and_the_service_keeps_running() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("nonexistent", 0.5));
        running.mailbox.act(set("intel_backlight", f64::NAN));
        running.mailbox.act(step("nonexistent", 1));
        // there's no bus
        running.mailbox.act(set("intel_backlight", 0.5));
        running.mailbox.act(step("intel_backlight", 1));

        fake.set("intel_backlight", 120).unwrap();
        until_brightness(&mut running, 120).await;
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_bus_that_never_answers_drops_the_write_and_the_service_keeps_running() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let hung = fake.dir.path().join("hung-bus");
        let _bus = std::os::unix::net::UnixListener::bind(&hung).unwrap();
        let mut running = start(Backends {
            system_bus: format!("unix:path={}", hung.display()),
            ..fake.backends()
        });
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.5));
        // the write is waiting for the bus by the time the uevent arrives
        sleep(Duration::from_secs(1)).await;
        fake.set("intel_backlight", 120).unwrap();
        until_brightness(&mut running, 120).await;
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

// Writes through logind. Real time: the bus is another process, and paused time would let a
// timeout run out while it answers.

/// A write as logind received it: `SetBrightness backlight NAME VALUE`.
type Write = String;

/// The shared fake logind on `bus`: it does what logind and the kernel do for `SetBrightness`,
/// writing the attribute and sending the class's uevent.
struct FakeLogind {
    logind: Logind,
    writes: mpsc::UnboundedReceiver<Write>,
}

impl FakeLogind {
    async fn start(bus: &PrivateBus, sysfs: &FakeSysfs) -> Self {
        let (logind, writes) = Logind::start(&bus.address, Logind::permissive())
            .await
            .unwrap();
        let leds = Sysfs::leds(sysfs.leds.root().to_owned(), sysfs.uevents().to_owned()).unwrap();
        let sysfs = Sysfs::at(sysfs.root().to_owned(), sysfs.uevents().to_owned()).unwrap();
        logind.writes_brightness_to(sysfs).await;
        logind.writes_leds_to(leds).await;
        Self { logind, writes }
    }

    async fn next_write(&mut self) -> Write {
        timeout(PATIENCE, self.writes.recv())
            .await
            .expect("no write arrived")
            .unwrap()
    }

    /// Fails if a write arrives within `quiet`.
    async fn no_write_within(&mut self, quiet: Duration) {
        assert!(
            timeout(quiet, self.writes.recv()).await.is_err(),
            "a write was sent"
        );
    }
}

fn on_bus(sysfs: &FakeSysfs, bus: &PrivateBus) -> Backends {
    Backends {
        system_bus: bus.address.clone(),
        ..sysfs.backends()
    }
}

fn written(device: &str, brightness: u32) -> Write {
    format!("SetBrightness backlight {device} {brightness}")
}

#[tokio::test]
async fn a_write_is_loginds_set_brightness_with_the_absolute_step() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.3));
        assert_eq!(logind.next_write().await, written("intel_backlight", 120));
        // the uevent that followed the write brought it into the state
        until_brightness(&mut running, 120).await;

        running.mailbox.act(set("intel_backlight", 7.0));
        assert_eq!(logind.next_write().await, written("intel_backlight", 400));
        running.shutdown().await;
    })
    .await;
}

/// A drag on a device with few steps asks fractions inside one step's range while the device's
/// brightness follows each write: the writes are the same step, never back and forth.
#[tokio::test]
async fn a_drag_inside_one_step_writes_that_step_each_time() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("acpi_video0", "firmware", 3, 7).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        for fraction in [0.44, 0.45, 0.46, 0.47] {
            running.mailbox.act(set("acpi_video0", fraction));
            assert_eq!(logind.next_write().await, written("acpi_video0", 3));
            running.settled().await;
        }
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_step_moves_one_hardware_step_and_steps_in_a_row_add_up() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("acpi_video0", "firmware", 3, 7).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind
            .logind
            .slow_brightness(1, Duration::from_millis(400))
            .await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(step("acpi_video0", 1));
        assert_eq!(logind.next_write().await, written("acpi_video0", 4));
        // asked before the first write has ended and its uevent has come: from step 4, not 3
        running.mailbox.act(step("acpi_video0", 1));
        assert_eq!(logind.next_write().await, written("acpi_video0", 5));
        until_brightness(&mut running, 5).await;

        running.mailbox.act(step("acpi_video0", -1));
        assert_eq!(logind.next_write().await, written("acpi_video0", 4));
        until_brightness(&mut running, 4).await;

        // at the top there is nothing to write
        running.mailbox.act(step("acpi_video0", 100));
        assert_eq!(logind.next_write().await, written("acpi_video0", 7));
        until_brightness(&mut running, 7).await;
        running.mailbox.act(step("acpi_video0", 1));
        logind.no_write_within(Duration::from_millis(300)).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_refused_write_is_dropped_and_the_next_one_goes_through() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind.logind.refuse_brightness(1).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.1));
        assert_eq!(logind.next_write().await, written("intel_backlight", 40));
        running.mailbox.act(set("intel_backlight", 0.9));
        assert_eq!(logind.next_write().await, written("intel_backlight", 360));
        until_brightness(&mut running, 360).await;
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_write_logind_never_answers_is_dropped_and_the_next_one_goes_through() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind.logind.hang_brightness(1).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.1));
        assert_eq!(logind.next_write().await, written("intel_backlight", 40));
        running.mailbox.act(set("intel_backlight", 0.9));
        assert_eq!(logind.next_write().await, written("intel_backlight", 360));
        until_brightness(&mut running, 360).await;
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn writes_reach_logind_once_it_is_on_the_bus() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.1));
        // the first write fails, and nothing is kept of the failed connection: the next one is
        // asked once logind is there
        running.settled().await;
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        running.mailbox.act(set("intel_backlight", 0.9));
        assert_eq!(logind.next_write().await, written("intel_backlight", 360));
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    })
    .await;
}

/// How late a slow `SetBrightness` is answered: longer than any wait below.
const SLOW: Duration = Duration::from_millis(1500);

#[tokio::test]
async fn a_uevent_is_served_while_a_write_waits_for_logind() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind.logind.slow_brightness(1, SLOW).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.1));
        assert_eq!(logind.next_write().await, written("intel_backlight", 40));
        // logind is still answering: the kernel's change is in the state well before it
        sysfs.set("intel_backlight", 120).unwrap();
        let state = timeout(SLOW / 3, until_brightness(&mut running, 120))
            .await
            .expect("a uevent waited for the write");
        assert_eq!(state.devices, [device("intel_backlight", 120, 400)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn two_writes_end_at_the_second_value_when_the_first_is_slow() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind
            .logind
            .slow_brightness(1, Duration::from_millis(600))
            .await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.1));
        assert_eq!(logind.next_write().await, written("intel_backlight", 40));
        // the second goes to logind after the first has been answered, not before
        running.mailbox.act(set("intel_backlight", 0.9));
        assert_eq!(logind.next_write().await, written("intel_backlight", 360));
        until_brightness(&mut running, 360).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn of_several_writes_waiting_for_a_slow_one_only_the_last_is_sent() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind
            .logind
            .slow_brightness(1, Duration::from_millis(600))
            .await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("intel_backlight", 0.1));
        assert_eq!(logind.next_write().await, written("intel_backlight", 40));
        for fraction in [0.3, 0.5, 0.9] {
            running.mailbox.act(set("intel_backlight", fraction));
        }
        assert_eq!(logind.next_write().await, written("intel_backlight", 360));
        until_brightness(&mut running, 360).await;
        logind.no_write_within(Duration::from_millis(300)).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn devices_write_on_their_own_while_one_is_slow() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("acpi_video0", "firmware", 3, 7).unwrap();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        logind.logind.slow_brightness(1, SLOW).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set("acpi_video0", 0.9));
        assert_eq!(logind.next_write().await, written("acpi_video0", 6));
        running.mailbox.act(set("intel_backlight", 0.1));
        let second = timeout(SLOW / 3, logind.next_write())
            .await
            .expect("another device's write waited");
        assert_eq!(second, written("intel_backlight", 40));
        running.shutdown().await;
    })
    .await;
}

// Keyboard backlights, LEDs of the leds class.

const KEYBOARD: &str = "tpacpi::kbd_backlight";

fn keyboards(running: &Running) -> Vec<Device> {
    running.snapshot.borrow().keyboards.clone()
}

/// A window that reads `keyboards`.
fn reads_keyboards() -> DemandOf<Backlight> {
    Demand::default().read(BacklightView::KEYBOARDS)
}

fn written_to_leds(device: &str, brightness: u32) -> Write {
    format!("SetBrightness leds {device} {brightness}")
}

#[tokio::test(start_paused = true)]
async fn the_keyboard_backlights_are_listed_and_other_leds_are_not() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        fake.leds.create(KEYBOARD, "", 0, 2).unwrap();
        fake.leds.create("input3::capslock", "", 1, 1).unwrap();
        let mut running = start(fake.backends());

        running.reach(&Availability::Available).await;
        assert_eq!(keyboards(&running), [device(KEYBOARD, 0, 2)]);
        assert_eq!(devices(&running), [device("intel_backlight", 200, 400)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_keyboard_led_that_comes_or_goes_changes_the_list_and_sends_no_event() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;
        assert_eq!(keyboards(&running), []);

        fake.leds.add(KEYBOARD, "", 1, 2).unwrap();
        until(&mut running.snapshot, |state| state.keyboards.len() == 1).await;
        // another LED's uevent reads nothing
        fake.leds.add("input3::capslock", "", 1, 1).unwrap();
        assert_unchanged(&mut running).await;
        fake.leds.remove(KEYBOARD).unwrap();
        until(&mut running.snapshot, |state| state.keyboards.is_empty()).await;
        running.no_event().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn keyboards_alone_leave_the_service_available_with_the_keyboards() {
    local(async {
        let fake = FakeSysfs::new();
        fake.leds.create(KEYBOARD, "", 1, 2).unwrap();
        let mut running = start(fake.backends());

        running.reach(&Availability::Available).await;
        assert_eq!(devices(&running), []);
        assert_eq!(keyboards(&running).len(), 1);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_hardware_change_is_read_while_a_window_reads_the_keyboards_and_is_an_event() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        fake.leds.create(KEYBOARD, "", 0, 2).unwrap();
        fake.leds.create_hw_changed(KEYBOARD).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;
        running.mailbox.demand(reads_keyboards());
        running.settled().await;

        fake.leds.hw_change(KEYBOARD, 2).unwrap();
        until(&mut running.snapshot, |state| {
            state.keyboards.first().map(|keyboard| keyboard.brightness) == Some(2)
        })
        .await;
        assert_eq!(
            running.event::<KeyboardChanged>().await,
            KeyboardChanged {
                id: KEYBOARD.into(),
                brightness: 1.0
            }
        );
        // the screen's event is for the screen
        running.no_event().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_hardware_change_waits_while_no_window_reads_the_keyboards() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        fake.leds.create(KEYBOARD, "", 0, 2).unwrap();
        fake.leds.create_hw_changed(KEYBOARD).unwrap();
        let mut running = start(fake.backends());
        running.reach(&Availability::Available).await;

        fake.leds.hw_change(KEYBOARD, 2).unwrap();
        assert_unchanged(&mut running).await;

        // what a window finds when it starts reading is current
        running.mailbox.demand(reads_keyboards());
        until(&mut running.snapshot, |state| {
            state.keyboards.first().map(|keyboard| keyboard.brightness) == Some(2)
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_keyboard_without_a_hardware_file_is_still_listed() {
    local(async {
        let fake = FakeSysfs::new();
        fake.create("intel_backlight", "raw", 200, 400).unwrap();
        // a regular file, which a poll refuses
        fake.leds.create(KEYBOARD, "", 0, 2).unwrap();
        fs::write(
            fake.leds
                .root()
                .join(KEYBOARD)
                .join("brightness_hw_changed"),
            "",
        )
        .unwrap();
        let mut running = start(fake.backends());
        running.mailbox.demand(reads_keyboards());
        running.reach(&Availability::Available).await;
        assert_eq!(keyboards(&running), [device(KEYBOARD, 0, 2)]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_keyboard_write_goes_to_logind_as_leds_and_the_keyboard_is_read_again_after_it() {
    local(async {
        let bus = PrivateBus::start();
        let sysfs = FakeSysfs::new();
        sysfs.create("intel_backlight", "raw", 200, 400).unwrap();
        sysfs.leds.create(KEYBOARD, "", 0, 2).unwrap();
        let mut logind = FakeLogind::start(&bus, &sysfs).await;
        let mut running = start(on_bus(&sysfs, &bus));
        running.reach(&Availability::Available).await;

        running.mailbox.act(set(KEYBOARD, 1.0));
        assert_eq!(logind.next_write().await, written_to_leds(KEYBOARD, 2));
        // the leds class sends no uevent: the service read it after its own write
        let state = until(&mut running.snapshot, |state| {
            state.keyboards.first().map(|keyboard| keyboard.brightness) == Some(2)
        })
        .await;
        assert_eq!(state.devices, [device("intel_backlight", 200, 400)]);
        assert_eq!(
            running.event::<KeyboardChanged>().await,
            KeyboardChanged {
                id: KEYBOARD.into(),
                brightness: 1.0
            }
        );

        // off is a step of its own, for a fraction and for a key
        running.mailbox.act(set(KEYBOARD, 0.2));
        assert_eq!(logind.next_write().await, written_to_leds(KEYBOARD, 0));
        running.mailbox.act(step(KEYBOARD, 1));
        assert_eq!(logind.next_write().await, written_to_leds(KEYBOARD, 1));
        until(&mut running.snapshot, |state| {
            state.keyboards.first().map(|keyboard| keyboard.brightness) == Some(1)
        })
        .await;
        running.mailbox.act(step(KEYBOARD, -5));
        assert_eq!(logind.next_write().await, written_to_leds(KEYBOARD, 0));
        running.shutdown().await;
    })
    .await;
}
