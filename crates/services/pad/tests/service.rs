//! The pad service on the actor runtime, against fake controllers: Unix sockets in a directory
//! standing in for `/dev/input`, which the test feeds recorded `struct input_event`s, a fake
//! compositor for desktop mode's virtual devices (`compositor/`), and a fake UI thread that
//! reports the session lock. Nothing here opens a real controller or reaches the user's
//! compositor.
//!
//! Most tests run in virtual time, where timings are exact. Those with the compositor run in real
//! time: it answers over a real socket on a thread, which a clock that jumps ahead whenever the
//! runtime is idle would outrun.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

mod compositor;

use std::assert_matches;
use std::ffi::c_long;
use std::fs;
use std::future::Future;
use std::io::Write as _;
use std::mem::size_of;
use std::ops::{ControlFlow, Deref, DerefMut};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::{Shape as _, Value};
use atria_core::ui::{LockScreen, LockState, Platform, Presented, Ui};
use atria_pad::{
    Axis, Backends, Button, CloseWheel, Controllers, Description, Desktop, DesktopFailure, Key,
    Layout, Pad, PadConfig, PadGrab, PadKeysToShell, PadPointer, PadState, events,
};
use atria_test_support::until;
use compositor::{Fake, Offers, Seen};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{LocalSet, yield_now};
use tokio::time::{Instant, sleep, timeout};

/// A wait that should end fails instead of hanging: at once in virtual time, after a minute in
/// real time.
const PATIENCE: Duration = Duration::from_secs(60);
const A_DAY: Duration = Duration::from_hours(24);

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const BTN_LEFT: u16 = 0x110;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_MODE: u16 = 0x13c;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_UP: u16 = 0x220;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_Z: u16 = 0x02;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
/// `struct input_event`: a `struct timeval`, then type, code, and value.
const EVENT: usize = 2 * size_of::<c_long>() + 8;

/// A `DualSense` on USB, as hid-playstation describes it.
fn dualsense() -> Description {
    let axis = |code, min, max| Axis {
        code,
        min,
        max,
        flat: 0,
    };
    Description {
        name: "Sony Interactive Entertainment DualSense Wireless Controller".into(),
        phys: "usb-0000:00:14.0-2/input3".into(),
        uniq: "a0:ab:51:00:00:01".into(),
        sysfs: "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.3/0003:054C:0CE6.0005/input/input31".into(),
        driver: "playstation".into(),
        vendor: 0x054c,
        keys: vec![
            BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_TL2, BTN_TR2, BTN_MODE,
        ],
        axes: vec![
            axis(ABS_X, 0, 255),
            axis(ABS_Y, 0, 255),
            axis(ABS_RX, 0, 255),
            axis(ABS_RY, 0, 255),
            axis(ABS_Z, 0, 255),
            axis(ABS_RZ, 0, 255),
            axis(ABS_HAT0X, -1, 1),
            axis(ABS_HAT0Y, -1, 1),
        ],
    }
}

/// An Xbox 360 pad on xpad.
fn xbox() -> Description {
    Description {
        name: "Microsoft X-Box 360 pad".into(),
        phys: "usb-0000:00:14.0-1/input0".into(),
        uniq: String::new(),
        sysfs: "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-1/1-1:1.0/input/input20".into(),
        driver: "xpad".into(),
        vendor: 0x045e,
        ..dualsense()
    }
}

/// Lets the service take what the test wrote. A yield polls the I/O driver without moving the
/// paused clock, which the next timer otherwise would before the service runs.
async fn settle() {
    for _ in 0..20 {
        yield_now().await;
    }
}

/// The device directory, the compositor's socket, and the controllers plugged into it.
struct Fakes {
    dir: TempDir,
}

impl Fakes {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("input")).unwrap();
        Self { dir }
    }

    fn input(&self) -> PathBuf {
        self.dir.path().join("input")
    }

    fn wayland(&self) -> PathBuf {
        self.dir.path().join("wayland-0")
    }

    /// The controllers, and a compositor socket that nothing listens on until the test starts a
    /// [`Fake`].
    fn backends(&self) -> Backends {
        Backends {
            controllers: Controllers::Sockets(self.input()),
            compositor: Some(self.wayland()),
        }
    }

    fn compositor(&self, offers: Offers) -> Fake {
        Fake::start(&self.wayland(), offers)
    }

    /// Plugs in a controller: its description, then its socket, as udev would create a node.
    fn plug(&self, node: &str, description: &Description) -> UnixListener {
        fs::write(
            self.input().join(format!("{node}.json")),
            serde_json_bytes(description),
        )
        .unwrap();
        UnixListener::bind(self.input().join(node)).unwrap()
    }

    /// Plugs in a controller nobody may open yet: moved in without permissions, as devtmpfs
    /// creates a node before udev grants access.
    fn plug_locked(&self, node: &str, description: &Description) -> UnixListener {
        fs::write(
            self.input().join(format!("{node}.json")),
            serde_json_bytes(description),
        )
        .unwrap();
        let outside = self.dir.path().join(node);
        let listener = UnixListener::bind(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o000)).unwrap();
        fs::rename(&outside, self.input().join(node)).unwrap();
        listener
    }

    /// Plugs in a controller whose description can't be read until the test writes it: the file is
    /// a FIFO, so opening the node blocks the way waking a suspended device does.
    fn plug_slow(&self, node: &str) -> (UnixListener, PathBuf) {
        let description = self.input().join(format!("{node}.json"));
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &description,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
        (
            UnixListener::bind(self.input().join(node)).unwrap(),
            description,
        )
    }

    fn grant(&self, node: &str) {
        fs::set_permissions(self.input().join(node), fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn serde_json_bytes(description: &Description) -> Vec<u8> {
    serde_json::to_vec(description).unwrap()
}

/// The test's end of a controller's connection.
struct Controller(UnixStream);

impl Controller {
    async fn accept(listener: &UnixListener) -> Self {
        let (stream, _) = timeout(PATIENCE, listener.accept())
            .await
            .expect("the service never connected")
            .unwrap();
        Self(stream)
    }

    /// Sends events and the frame's end, then lets the service take them.
    async fn send(&mut self, events: &[(u16, u16, i32)]) {
        let mut bytes = Vec::new();
        for &(kind, code, value) in events.iter().chain(&[(EV_SYN, 0, 0)]) {
            bytes.extend_from_slice(&[0; EVENT - 8]);
            bytes.extend_from_slice(&kind.to_ne_bytes());
            bytes.extend_from_slice(&code.to_ne_bytes());
            bytes.extend_from_slice(&value.to_ne_bytes());
        }
        self.0.write_all(&bytes).await.unwrap();
        settle().await;
    }

    /// What the service said about the grab: `1` taken, `0` given back.
    async fn grab(&mut self) -> u8 {
        timeout(PATIENCE, self.0.read_u8())
            .await
            .expect("no grab")
            .unwrap()
    }

    async fn assert_no_grab_change(&mut self) {
        settle().await;
        let mut byte = [0];
        assert!(
            timeout(Duration::from_millis(1), self.0.read(&mut byte))
                .await
                .is_err(),
            "the grab changed: {byte:?}"
        );
    }
}

/// The UI thread's platform as far as the pad needs it: it keeps the lock watches the service
/// registers, and the test reports the lock to them.
#[derive(Default)]
struct Session {
    watches: Mutex<Vec<Watch>>,
    state: Mutex<Option<LockState>>,
    /// Whether a watch hears no state at its registration: the first report is late.
    late: std::sync::atomic::AtomicBool,
}

type Watch = Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>;

impl Session {
    fn ui(self: &Arc<Self>) -> Ui {
        let session = Arc::clone(self);
        Ui::new(move |job| job(&*session))
    }

    fn lock(&self, state: LockState) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
        let mut watches = self.watches.lock().unwrap_or_else(PoisonError::into_inner);
        watches.retain_mut(|watch| watch(state).is_continue());
    }
}

impl Platform for Session {
    fn lock_supported(&self) -> bool {
        true
    }
    fn lock_session(&self) -> Result<(), String> {
        Err("a fake".into())
    }
    fn unlock_session(&self) {}
    fn watch_lock(&self, mut report: Watch) {
        let state = (*self.state.lock().unwrap_or_else(PoisonError::into_inner))
            .unwrap_or(LockState::Unlocked);
        if !self.late.load(std::sync::atomic::Ordering::Relaxed) && report(state).is_break() {
            return;
        }
        self.watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(report);
    }
    fn watch_lock_screen(&self, _report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {}
    fn watch_lock_activity(&self, _report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {}
    fn watchdog_while_locked(&self) {}
    fn set_lock_window_kind(&self, _present: bool) {}
    fn request(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }
    fn after_presented(&self, _global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        done(Presented::NotShown);
    }
    fn quit(&self) {}
    fn runtime_dir(&self) -> Option<PathBuf> {
        None
    }
}

/// The running service, and the UI thread's platform it reports the lock through.
struct Started {
    running: atria_test_support::Running<Pad>,
    session: Arc<Session>,
}

impl Deref for Started {
    type Target = atria_test_support::Running<Pad>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl DerefMut for Started {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

type Running = Started;

fn start(backends: Backends) -> Running {
    let session = Arc::new(Session::default());
    Started {
        running: atria_test_support::Running::start(PadConfig::new(backends, session.ui())),
        session,
    }
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// What the windows place: the virtual devices, and the keys going to the shell.
fn wanting(pointer: bool, keys_to_shell: bool) -> DemandOf<Pad> {
    grabbing(false, pointer, keys_to_shell)
}

/// What the windows place, the grab of the controllers too.
fn grabbing(grab: bool, pointer: bool, keys_to_shell: bool) -> DemandOf<Pad> {
    let mut demand = Demand::default();
    if grab {
        demand = demand.place(PadGrab);
    }
    if pointer {
        demand = demand.place(PadPointer);
    }
    if keys_to_shell {
        demand = demand.place(PadKeysToShell);
    }
    demand
}

/// The next handler call must be this button, named as the library's `PadButton` names it.
async fn button(running: &mut Running, name: &'static str, pressed: bool) {
    let event = running.event::<events::ButtonChanged>().await;
    let named = Button::from_value(&Value::variant("PadButton", name));
    assert_eq!(
        event,
        events::ButtonChanged {
            button: named.expect("a button of the library"),
            pressed
        }
    );
}

/// The next handler call must be this key, named as the library's `PadKey` names it.
async fn key(running: &mut Running, name: &'static str) {
    let event = running.event::<events::KeyPressed>().await;
    let named = Key::from_value(&Value::variant("PadKey", name));
    assert_eq!(
        event,
        events::KeyPressed {
            key: named.expect("a key of the library")
        }
    );
}

async fn wheel(running: &mut Running, open: bool) {
    assert_eq!(
        running.event::<events::WheelChanged>().await,
        events::WheelChanged { open }
    );
}

fn names(state: &PadState) -> Vec<&str> {
    state
        .controllers
        .iter()
        .map(|controller| controller.name.as_str())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn controllers_are_found_at_the_start_and_as_they_come_and_go() {
    local(async {
        let fakes = Fakes::new();
        let first = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let _first = Controller::accept(&first).await;
        pad.until_available().await;
        let state = until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
        assert_eq!(state.controllers[0].layout, Layout::PlayStation);
        assert_eq!(state.layout, Layout::PlayStation);

        let second = fakes.plug("event7", &xbox());
        let second = Controller::accept(&second).await;
        let state = until(&mut pad.snapshot, |state| state.controllers.len() == 2).await;
        assert_eq!(
            names(&state),
            [
                "Sony Interactive Entertainment DualSense Wireless Controller",
                "Microsoft X-Box 360 pad"
            ]
        );
        assert_eq!(state.layout, Layout::Xbox, "the one connected last");

        // unplugged: its connection ends, or its node goes
        drop(second);
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
        fs::remove_file(fakes.input().join("event3")).unwrap();
        until(&mut pad.snapshot, |state| state.controllers.is_empty()).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_xbox_controller_over_bluetooth_has_xbox_labels() {
    local(async {
        let fakes = Fakes::new();
        let bluetooth = Description {
            driver: "microsoft".into(),
            vendor: 0x045e,
            sysfs: "/sys/devices/virtual/misc/uhid/0005:045E:0B13.0007/input/input33".into(),
            ..xbox()
        };
        let listener = fakes.plug("event3", &bluetooth);
        let mut pad = start(fakes.backends());
        let _controller = Controller::accept(&listener).await;
        let state = until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
        assert_eq!(state.controllers[0].layout, Layout::Xbox);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn virtual_devices_and_other_input_devices_are_skipped() {
    local(async {
        let fakes = Fakes::new();
        let mut pad = start(fakes.backends());
        pad.until_available().await;

        let steam = Description {
            name: "Microsoft X-Box 360 pad 0".into(),
            sysfs: "/sys/devices/virtual/input/input40".into(),
            driver: String::new(),
            ..xbox()
        };
        let _steam = fakes.plug("event10", &steam);
        let keyboard = Description {
            name: "AT Translated Set 2 keyboard".into(),
            sysfs: "/sys/devices/platform/i8042/serio0/input/input0".into(),
            keys: vec![1, 28, 103],
            axes: Vec::new(),
            ..Description::default()
        };
        let _keyboard = fakes.plug("event0", &keyboard);
        let real = fakes.plug("event11", &dualsense());
        let _real = Controller::accept(&real).await;
        let state = until(&mut pad.snapshot, |state| !state.controllers.is_empty()).await;
        assert_eq!(
            names(&state),
            ["Sony Interactive Entertainment DualSense Wireless Controller"]
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_controller_is_opened_once_udev_grants_access() {
    local(async {
        let fakes = Fakes::new();
        let mut pad = start(fakes.backends());
        pad.until_available().await;

        let listener = fakes.plug_locked("event5", &dualsense());
        settle().await;
        assert_eq!(pad.snapshot.borrow().controllers, []);
        fakes.grant("event5");
        let _controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
    })
    .await;
}

/// Real time: the open of `event6` blocks a thread of the blocking pool.
#[tokio::test]
async fn a_grant_that_lands_while_an_open_job_runs_still_opens_the_node() {
    local(async {
        let fakes = Fakes::new();
        let mut pad = start(fakes.backends());
        pad.until_available().await;

        // both appear before the service runs again, so one job opens them: `event5` fails for
        // want of access, then the job waits for `event6`'s description
        let locked = fakes.plug_locked("event5", &dualsense());
        let (slow, description) = fakes.plug_slow("event6");
        // opening the FIFO for writing returns once the job reads it, which is after `event5`
        let mut writer = atria_core::spawn_blocking(move || {
            fs::OpenOptions::new().write(true).open(description)
        })
        .await
        .unwrap()
        .unwrap();
        // udev's ACL arrives while the job is out
        fakes.grant("event5");
        sleep(Duration::from_millis(100)).await;
        let bytes = serde_json_bytes(&dualsense());
        atria_core::spawn_blocking(move || writer.write_all(&bytes))
            .await
            .unwrap()
            .unwrap();

        let _slow = Controller::accept(&slow).await;
        let _locked = Controller::accept(&locked).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 2).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn presses_arrive_as_events_in_order() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;

        controller.send(&[(EV_KEY, BTN_SOUTH, 1)]).await;
        controller.send(&[(EV_KEY, BTN_SOUTH, 0)]).await;
        controller.send(&[(EV_KEY, BTN_TL2, 1)]).await;
        button(&mut pad, "cross", true).await;
        key(&mut pad, "confirm").await;
        button(&mut pad, "cross", false).await;
        button(&mut pad, "l2", true).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_held_d_pad_repeats_on_time_and_stops_when_released() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;

        controller.send(&[(EV_ABS, ABS_HAT0Y, 1)]).await;
        let pressed = Instant::now();
        button(&mut pad, "down", true).await;
        key(&mut pad, "down").await;
        key(&mut pad, "down").await;
        assert_eq!(pressed.elapsed(), Duration::from_millis(350));
        key(&mut pad, "down").await;
        assert_eq!(pressed.elapsed(), Duration::from_millis(430));

        controller.send(&[(EV_ABS, ABS_HAT0Y, 0)]).await;
        button(&mut pad, "down", false).await;
        sleep(A_DAY).await;
        pad.no_event().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn holding_the_ps_button_opens_the_wheel_which_follows_the_stick_until_closed() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;

        controller.send(&[(EV_KEY, BTN_MODE, 1)]).await;
        let pressed = Instant::now();
        button(&mut pad, "guide", true).await;
        until(&mut pad.snapshot, |state| state.wheel.is_some()).await;
        assert_eq!(pressed.elapsed(), Duration::from_millis(400));
        wheel(&mut pad, true).await;

        controller
            .send(&[(EV_ABS, ABS_X, 255), (EV_ABS, ABS_Y, 0)])
            .await;
        let state = until(&mut pad.snapshot, |state| {
            state.wheel.is_some_and(|stick| stick.x > 0.9)
        })
        .await;
        let stick = state.wheel.unwrap();
        assert!(
            (stick.x - 1.0).abs() < 1e-9 && (stick.y + 1.0).abs() < 1e-9,
            "{stick:?}"
        );

        pad.mailbox.act(CloseWheel);
        until(&mut pad.snapshot, |state| state.wheel.is_none()).await;
        wheel(&mut pad, false).await;
        // the stick is the left one's D-pad again
        controller.send(&[(EV_ABS, ABS_Y, 128)]).await;
        button(&mut pad, "right", true).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_wheel_closes_when_its_controller_goes_away() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;

        controller.send(&[(EV_KEY, BTN_MODE, 1)]).await;
        until(&mut pad.snapshot, |state| state.wheel.is_some()).await;
        drop(controller);
        let state = until(&mut pad.snapshot, |state| state.wheel.is_none()).await;
        assert_eq!(state.controllers, []);
        button(&mut pad, "guide", true).await;
        wheel(&mut pad, true).await;
        button(&mut pad, "guide", false).await;
        wheel(&mut pad, false).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_lock_closes_the_wheel_and_nothing_opens_it_until_the_unlock() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
        controller.send(&[(EV_KEY, BTN_MODE, 1)]).await;
        until(&mut pad.snapshot, |state| state.wheel.is_some()).await;
        button(&mut pad, "guide", true).await;
        wheel(&mut pad, true).await;

        pad.session.lock(LockState::Locking);
        until(&mut pad.snapshot, |state| state.wheel.is_none()).await;
        wheel(&mut pad, false).await;
        controller.send(&[(EV_KEY, BTN_MODE, 0)]).await;
        button(&mut pad, "guide", false).await;
        controller.send(&[(EV_KEY, BTN_MODE, 1)]).await;
        button(&mut pad, "guide", true).await;
        sleep(Duration::from_secs(2)).await;
        assert_eq!(pad.snapshot.borrow().wheel, None);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn controllers_are_grabbed_while_asked_including_those_that_come_later() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut first = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
        first.assert_no_grab_change().await;

        pad.mailbox.demand(grabbing(true, false, false));
        assert_eq!(first.grab().await, b'1');
        assert!(pad.snapshot.borrow().grabbed);
        let listener = fakes.plug("event4", &xbox());
        let mut second = Controller::accept(&listener).await;
        assert_eq!(second.grab().await, b'1');

        pad.mailbox.demand(grabbing(false, false, false));
        assert_eq!(first.grab().await, b'0');
        assert_eq!(second.grab().await, b'0');
        assert!(!pad.snapshot.borrow().grabbed);

        // the run's end gives them back while the element is still placed
        pad.mailbox.demand(grabbing(true, false, false));
        assert_eq!(first.grab().await, b'1');
        assert_eq!(second.grab().await, b'1');
        pad.running.shutdown().await;
        assert_eq!(first.grab().await, b'0');
        assert_eq!(second.grab().await, b'0');
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_controller_that_cant_be_changed_is_logged_and_the_run_goes_on() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;

        pad.mailbox.demand(grabbing(true, false, false));
        assert_eq!(controller.grab().await, b'1');
        until(&mut pad.snapshot, |state| state.grabbed).await;

        // a node that refuses the change: the service can't write to it any more
        rustix::net::shutdown(&controller.0, rustix::net::Shutdown::Read).unwrap();
        pad.mailbox.demand(grabbing(false, false, false));
        until(&mut pad.snapshot, |state| !state.grabbed).await;
        pad.until_available().await;
    })
    .await;
}

/// The virtual devices' requests: only what a test names, without the frames that end them.
fn keys(seen: &[Seen]) -> Vec<(u32, bool)> {
    seen.iter()
        .filter_map(|seen| match seen {
            Seen::Key { key, pressed } => Some((*key, *pressed)),
            _ => None,
        })
        .collect()
}

fn has_keymap(seen: &[Seen]) -> bool {
    seen.iter().any(|seen| matches!(seen, Seen::Keymap(_)))
}

fn has_pointer_and_keyboard_gone(seen: &[Seen]) -> bool {
    seen.contains(&Seen::PointerDestroyed) && seen.contains(&Seen::KeyboardDestroyed)
}

/// A pad with a controller and the pointer placed, against a fake compositor, in real time. The
/// keymap has been seen and forgotten.
async fn desktop_on() -> (Fakes, Fake, Running, Controller) {
    let fakes = Fakes::new();
    let listener = fakes.plug("event3", &dualsense());
    let compositor = fakes.compositor(Offers::ALL);
    let mut pad = start(fakes.backends());
    let controller = Controller::accept(&listener).await;
    until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
    pad.mailbox.demand(wanting(true, false));
    until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
    let seen = compositor.seen_until(has_keymap).await;
    assert_eq!(seen.len(), 1, "the keymap comes first and alone: {seen:?}");
    compositor.clear();
    (fakes, compositor, pad, controller)
}

fn left_button(pressed: bool) -> Seen {
    Seen::Button {
        button: u32::from(BTN_LEFT),
        pressed,
    }
}

#[tokio::test]
async fn the_triggers_click_and_the_left_stick_points() {
    local(async {
        let (_fakes, compositor, mut pad, mut controller) = desktop_on().await;

        // R2 clicks
        controller.send(&[(EV_KEY, BTN_TR2, 1)]).await;
        let seen = compositor.seen_until(|seen| seen.len() == 2).await;
        assert_eq!(seen, [left_button(true), Seen::Frame]);
        compositor.clear();
        controller.send(&[(EV_KEY, BTN_TR2, 0)]).await;
        let seen = compositor.seen_until(|seen| seen.len() == 2).await;
        assert_eq!(seen, [left_button(false), Seen::Frame]);
        button(&mut pad, "r2", true).await;
        button(&mut pad, "r2", false).await;

        // the left stick points: right, pixels at a time
        compositor.clear();
        controller.send(&[(EV_ABS, ABS_X, 255)]).await;
        let moved = |seen: &[Seen]| -> i64 {
            seen.iter()
                .map(|seen| match seen {
                    Seen::Motion { dx, dy } => {
                        assert_eq!(*dy, 0);
                        *dx
                    }
                    _ => 0,
                })
                .sum()
        };
        let seen = compositor.seen_until(|seen| moved(seen) >= 100).await;
        assert!(
            seen.iter()
                .all(|seen| matches!(seen, Seen::Motion { dx, .. } if *dx > 0)
                    || *seen == Seen::Frame),
            "{seen:?}"
        );
        controller.send(&[(EV_ABS, ABS_X, 128)]).await;
        // a click after the centring: the motion that came before it is seen by now
        controller.send(&[(EV_KEY, BTN_TR2, 1)]).await;
        controller.send(&[(EV_KEY, BTN_TR2, 0)]).await;
        compositor
            .seen_until(|seen| seen.contains(&left_button(false)))
            .await;
        let before = compositor.seen();
        sleep(Duration::from_millis(100)).await;
        assert_eq!(compositor.seen(), before, "the pointer kept moving");
        // pushed that far, it's the D-pad's right as well, for the shell's desktop actions
        button(&mut pad, "right", true).await;
        button(&mut pad, "right", false).await;
        button(&mut pad, "r2", true).await;
        button(&mut pad, "r2", false).await;
    })
    .await;
}

#[tokio::test]
async fn the_right_stick_scrolls_by_wheel_steps_and_up_is_negative() {
    local(async {
        let (_fakes, compositor, _pad, mut controller) = desktop_on().await;

        controller.send(&[(EV_ABS, ABS_RY, 0)]).await;
        let seen = compositor
            .seen_until(|seen| {
                seen.iter().any(|seen| {
                    matches!(
                        seen,
                        Seen::Scroll {
                            notches: Some(_),
                            ..
                        }
                    )
                })
            })
            .await;
        assert!(
            seen.contains(&Seen::AxisSource(0)),
            "from a wheel: {seen:?}"
        );
        assert!(
            seen.iter().all(|seen| match seen {
                Seen::Scroll {
                    axis,
                    value,
                    notches,
                } => *axis == 0 && *value < 0 && notches.is_none_or(|notches| notches == -1),
                _ => true,
            }),
            "{seen:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn the_d_pad_is_keys_while_the_applications_have_them_and_off_lets_go_of_what_is_held() {
    local(async {
        let (_fakes, compositor, mut pad, mut controller) = desktop_on().await;

        // the D-pad goes to the focused window while no window places `PadKeysToShell`
        controller.send(&[(EV_KEY, BTN_DPAD_UP, 1)]).await;
        compositor
            .seen_until(|seen| keys(seen) == [(103, true)])
            .await;
        button(&mut pad, "up", true).await;
        controller.send(&[(EV_KEY, BTN_DPAD_UP, 0)]).await;
        compositor
            .seen_until(|seen| keys(seen) == [(103, true), (103, false)])
            .await;
        // and to the shell while one does
        pad.mailbox.demand(wanting(true, true));
        pad.settled().await;
        controller.send(&[(EV_KEY, BTN_DPAD_DOWN, 1)]).await;
        button(&mut pad, "up", false).await;
        button(&mut pad, "down", true).await;
        key(&mut pad, "down").await;
        assert_eq!(keys(&compositor.seen()), [(103, true), (103, false)]);

        // taking the pointer away lets go of what is held, then destroys the devices
        controller.send(&[(EV_KEY, BTN_TR2, 1)]).await;
        compositor
            .seen_until(|seen| seen.contains(&left_button(true)))
            .await;
        compositor.clear();
        pad.mailbox.demand(wanting(false, true));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::Off).await;
        let seen = compositor.seen_until(has_pointer_and_keyboard_gone).await;
        let released = seen.iter().position(|seen| *seen == left_button(false));
        let destroyed = seen.iter().position(|seen| *seen == Seen::PointerDestroyed);
        assert!(
            released.is_some() && released < destroyed,
            "the button is released before the device goes: {seen:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_run_that_ends_with_a_button_held_releases_it_before_the_devices_go() {
    local(async {
        let (_fakes, compositor, pad, mut controller) = desktop_on().await;
        controller.send(&[(EV_KEY, BTN_TR2, 1)]).await;
        compositor
            .seen_until(|seen| seen.contains(&left_button(true)))
            .await;
        compositor.clear();
        pad.running.shutdown().await;
        let seen = compositor.seen_until(has_pointer_and_keyboard_gone).await;
        let released = seen.iter().position(|seen| *seen == left_button(false));
        let destroyed = seen.iter().position(|seen| *seen == Seen::PointerDestroyed);
        assert!(
            released.is_some() && released < destroyed,
            "the button is released before the device goes: {seen:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_lock_gives_the_controllers_back_and_ends_desktop_mode_until_the_unlock() {
    local(async {
        let fakes = Fakes::new();
        let listener = fakes.plug("event3", &dualsense());
        let compositor = fakes.compositor(Offers::ALL);
        let mut pad = start(fakes.backends());
        let mut controller = Controller::accept(&listener).await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
        pad.mailbox.demand(grabbing(true, true, false));
        assert_eq!(controller.grab().await, b'1');
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        compositor.seen_until(has_keymap).await;
        compositor.clear();

        pad.session.lock(LockState::Locked);
        assert_eq!(controller.grab().await, b'0');
        until(&mut pad.snapshot, |state| !state.grabbed).await;
        until(&mut pad.snapshot, |state| state.desktop == Desktop::Off).await;
        compositor.seen_until(has_pointer_and_keyboard_gone).await;

        // the wishes stay while locked: asking again changes nothing until the unlock
        compositor.clear();
        pad.mailbox.demand(grabbing(true, true, true));
        controller.assert_no_grab_change().await;
        assert_eq!(pad.snapshot.borrow().desktop, Desktop::Off);
        assert_eq!(compositor.seen(), []);

        pad.session.lock(LockState::Unlocked);
        assert_eq!(controller.grab().await, b'1');
        until(&mut pad.snapshot, |state| state.grabbed).await;
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        compositor.seen_until(has_keymap).await;
    })
    .await;
}

#[tokio::test]
async fn a_pad_makes_no_devices_before_the_first_lock_report_says_unlocked() {
    local(async {
        let fakes = Fakes::new();
        let compositor = fakes.compositor(Offers::ALL);
        let session = Arc::new(Session::default());
        session
            .late
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mut pad = Started {
            running: atria_test_support::Running::start(PadConfig::new(
                fakes.backends(),
                session.ui(),
            )),
            session,
        };
        pad.until_available().await;
        pad.mailbox.demand(wanting(true, false));
        // the devices would come over a socket: real time, not a few yields
        sleep(Duration::from_millis(200)).await;
        assert_eq!(pad.snapshot.borrow().desktop, Desktop::Off);
        assert_eq!(compositor.seen(), []);

        pad.session.lock(LockState::Locked);
        sleep(Duration::from_millis(50)).await;
        assert_eq!(pad.snapshot.borrow().desktop, Desktop::Off);
        pad.session.lock(LockState::Unlocked);
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
    })
    .await;
}

#[tokio::test]
async fn desktop_mode_fails_without_a_compositor_and_placing_the_pointer_anew_tries_again() {
    local(async {
        let fakes = Fakes::new();
        let mut pad = start(fakes.backends());
        pad.until_available().await;

        pad.mailbox.demand(wanting(true, false));
        let state = until(&mut pad.snapshot, |state| state.desktop != Desktop::Off).await;
        assert_matches!(
            state.desktop,
            Desktop::Failed {
                reason: DesktopFailure::Other,
                ..
            }
        );

        let compositor = fakes.compositor(Offers::ALL);
        pad.mailbox.demand(wanting(false, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::Off).await;
        pad.mailbox.demand(wanting(true, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        compositor.seen_until(has_keymap).await;
    })
    .await;
}

#[tokio::test]
async fn a_compositor_without_the_protocols_leaves_desktop_mode_unsupported_and_the_rest_on() {
    local(async {
        let wanted = [
            (
                Offers {
                    pointer: false,
                    keyboard: true,
                    ..Offers::ALL
                },
                "zwlr_virtual_pointer_manager_v1",
                "zwp_virtual_keyboard_manager_v1",
            ),
            (
                Offers {
                    pointer: true,
                    keyboard: false,
                    ..Offers::ALL
                },
                "zwp_virtual_keyboard_manager_v1",
                "zwlr_virtual_pointer_manager_v1",
            ),
        ];
        for (offers, missing, offered) in wanted {
            let fakes = Fakes::new();
            let listener = fakes.plug("event3", &dualsense());
            let compositor = fakes.compositor(offers);
            let mut pad = start(fakes.backends());
            let mut controller = Controller::accept(&listener).await;
            until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;

            pad.mailbox.demand(wanting(true, false));
            let state = until(&mut pad.snapshot, |state| state.desktop != Desktop::Off).await;
            let Desktop::Failed { reason, detail } = state.desktop.clone() else {
                panic!("desktop mode should have failed: {state:?}");
            };
            assert_eq!(reason, DesktopFailure::Unsupported);
            assert!(detail.contains(missing), "{detail}");
            assert!(!detail.contains(offered), "{detail}");
            assert_eq!(compositor.seen(), [], "no half a pair is made");

            // the controllers work on
            controller.send(&[(EV_KEY, BTN_DPAD_DOWN, 1)]).await;
            button(&mut pad, "down", true).await;
        }

        let fakes = Fakes::new();
        let _compositor = fakes.compositor(Offers {
            pointer: false,
            keyboard: false,
            ..Offers::ALL
        });
        let mut pad = start(fakes.backends());
        pad.until_available().await;
        pad.mailbox.demand(wanting(true, false));
        let state = until(&mut pad.snapshot, |state| state.desktop != Desktop::Off).await;
        let Desktop::Failed { detail, .. } = state.desktop.clone() else {
            panic!("{state:?}");
        };
        assert!(
            detail.contains("zwlr_virtual_pointer_manager_v1")
                && detail.contains("zwp_virtual_keyboard_manager_v1"),
            "{detail}"
        );
    })
    .await;
}

#[tokio::test]
async fn the_virtual_keyboard_gets_the_seats_own_keymap_or_the_six_keys_where_the_seat_has_none() {
    local(async {
        // sway tells a window the keymap again when another keyboard of the seat types, so the
        // same text keeps the user's layout, which a keymap of six keys would not
        let seats = "xkb_keymap { the user's layout }";
        let fakes = Fakes::new();
        let compositor = fakes.compositor(Offers {
            seat_keymap: Some(seats),
            ..Offers::ALL
        });
        let mut pad = start(fakes.backends());
        pad.until_available().await;
        pad.mailbox.demand(wanting(true, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        assert_eq!(
            compositor.seen_until(has_keymap).await,
            [Seen::Keymap(seats.to_owned())]
        );
        drop(compositor);

        let fakes = Fakes::new();
        let compositor = fakes.compositor(Offers::ALL);
        let mut pad = start(fakes.backends());
        pad.until_available().await;
        pad.mailbox.demand(wanting(true, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        let seen = compositor.seen_until(has_keymap).await;
        let [Seen::Keymap(keymap)] = &seen[..] else {
            panic!("{seen:?}");
        };
        assert!(keymap.contains("<RTRN> = 36"), "{keymap}");
    })
    .await;
}

#[tokio::test]
async fn a_compositor_that_goes_away_fails_desktop_mode_and_placing_the_pointer_anew_tries_again() {
    local(async {
        let fakes = Fakes::new();
        let compositor = fakes.compositor(Offers::ALL);
        let mut pad = start(fakes.backends());
        pad.until_available().await;
        pad.mailbox.demand(wanting(true, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        compositor.seen_until(has_keymap).await;

        drop(compositor);
        let state = until(&mut pad.snapshot, |state| state.desktop != Desktop::On).await;
        assert_matches!(state.desktop, Desktop::Failed { .. });

        let _compositor = fakes.compositor(Offers::ALL);
        pad.mailbox.demand(wanting(false, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::Off).await;
        pad.mailbox.demand(wanting(true, false));
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
    })
    .await;
}

#[tokio::test]
async fn the_shells_wishes_outlive_the_device_directory_going_away() {
    local(async {
        let fakes = Fakes::new();
        let compositor = fakes.compositor(Offers::ALL);
        let mut pad = start(fakes.backends());
        pad.until_available().await;
        pad.mailbox.demand(grabbing(true, true, true));
        until(&mut pad.snapshot, |state| state.grabbed).await;
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        compositor.seen_until(has_keymap).await;
        compositor.clear();

        fs::remove_dir(fakes.input()).unwrap();
        compositor.seen_until(has_pointer_and_keyboard_gone).await;
        pad.until_unavailable().await;

        compositor.clear();
        fs::create_dir(fakes.input()).unwrap();
        pad.until_available().await;
        until(&mut pad.snapshot, |state| state.desktop == Desktop::On).await;
        assert!(
            pad.snapshot.borrow().grabbed,
            "the placed element grabs again in the new run"
        );
        compositor.seen_until(has_keymap).await;
        let listener = fakes.plug("event3", &dualsense());
        let mut controller = Controller::accept(&listener).await;
        assert_eq!(controller.grab().await, b'1');
        // the keys still go to the shell: the demand is still placed
        controller.send(&[(EV_KEY, BTN_DPAD_DOWN, 1)]).await;
        button(&mut pad, "down", true).await;
        key(&mut pad, "down").await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_missing_device_directory_is_waited_for() {
    local(async {
        let fakes = Fakes::new();
        fs::remove_dir(fakes.input()).unwrap();
        let mut pad = start(fakes.backends());
        let Availability::Unavailable { detail, .. } = pad.until_unavailable().await else {
            panic!("until_unavailable returns an unavailable");
        };
        assert!(detail.contains("no device directory"), "{detail}");

        fs::create_dir(fakes.input()).unwrap();
        pad.until_available().await;
    })
    .await;
}

/// Real time: a blocked open can't be simulated with a paused clock.
#[tokio::test]
async fn a_slow_node_open_leaves_the_runtime_running() {
    local(async {
        let fakes = Fakes::new();
        let (listener, description) = fakes.plug_slow("event4");
        let mut pad = start(fakes.backends());

        // the runtime's timers still run while the first scan waits for the node
        let waited = Instant::now();
        sleep(Duration::from_millis(50)).await;
        assert!(waited.elapsed() < Duration::from_secs(1));
        assert_eq!(
            *pad.availability.borrow(),
            Availability::Starting,
            "the first scan is still waiting for the node"
        );

        let bytes = serde_json_bytes(&dualsense());
        atria_core::spawn_blocking(move || fs::write(description, bytes))
            .await
            .unwrap()
            .unwrap();
        let _controller = Controller::accept(&listener).await;
        pad.until_available().await;
        until(&mut pad.snapshot, |state| state.controllers.len() == 1).await;
    })
    .await;
}
