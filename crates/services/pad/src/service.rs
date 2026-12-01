//! The [`Pad`] service: follows the controllers, feeds their events to the state machine, wakes
//! at its deadlines, and makes the virtual pointer and keyboard while a [`PadPointer`] is placed.
//!
//! **What holds the actor up:** the start waits for the first open of the controllers' nodes (a
//! job on the blocking pool: opening a node can wake a suspended device), so the service is
//! available once the nodes listed have been opened. Making the virtual devices waits for the
//! compositor, at most [`CONNECT`]; ending them waits for it at most 250 ms, so that a button
//! release isn't dropped with its device. Nothing else waits.
//!
//! **What runs when:** the controllers are followed whenever the service runs, which is while a
//! loaded window references `Pad` or declares one of its handlers: they feed events that a hidden
//! window's handler hears, and no read of the view says so. The virtual devices exist only while
//! a counting window places `PadPointer`, and not while the session is locked.

use std::ffi::OsString;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use atria_core::actor::{Ctx, Needs, RetryWhen, Service, Surface, Work};
use atria_core::ui::{LockState, Ui};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};
use tracing::{debug, warn};

use crate::devices::{Change, Controllers, Devices};
use crate::events;
use crate::machine::{Machine, Out};
use crate::view::{CloseWheel, PadGrab, PadKeysToShell, PadPointer, PadView};
use crate::wayland::{Virtual, compositor_socket};
use crate::{Desktop, DesktopFailure, Error, KeysTo, PadState};

/// A directory of fake controllers' sockets that stands in for `/dev/input`.
const CONTROLLERS: &str = "ATRIA_TEST_PAD_CONTROLLERS";
/// Set in the headless test session, which must never reach the machine's controllers.
const HEADLESS: &str = "ATRIA_TEST_HEADLESS";
/// How long making the virtual devices waits for the compositor.
const CONNECT: Duration = Duration::from_secs(5);

/// Where the service finds its backends. Each is explicit, so that a test can't reach the real
/// ones: the machine's controllers, or the compositor of the user's session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// Where the controllers are.
    pub controllers: Controllers,
    /// The Wayland socket desktop mode's virtual pointer and keyboard connect to. `None`: desktop
    /// mode fails with [`DesktopFailure::Other`], which is what a test without a compositor gets.
    pub compositor: Option<PathBuf>,
}

impl Backends {
    /// The machine's own: the evdev nodes in `/dev/input`, and the compositor `$WAYLAND_DISPLAY`
    /// names, relative to `$XDG_RUNTIME_DIR` unless it is an absolute path.
    #[must_use]
    pub fn system() -> Self {
        Self {
            controllers: Controllers::Evdev,
            compositor: compositor_socket(|name| std::env::var_os(name)),
        }
    }

    /// The machine's own, unless a test names its own controllers with `$ATRIA_TEST_PAD_CONTROLLERS`.
    /// `None` in the headless session without a controller directory, or with a compositor outside
    /// the session, so that a test session can't open a real controller or make a pointer on the
    /// user's desktop.
    fn from_environment(var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let controllers =
            var(CONTROLLERS).map(|directory| Controllers::Sockets(PathBuf::from(directory)));
        let compositor = compositor_socket(&var);
        if let Some(session) = var(HEADLESS) {
            let inside = compositor
                .as_deref()
                .is_some_and(|socket| socket.starts_with(Path::new(&session)));
            if controllers.is_none() || !inside {
                return None;
            }
        }
        Some(Self {
            controllers: controllers.unwrap_or(Controllers::Evdev),
            compositor,
        })
    }
}

/// What outlives a run: the lock as the platform last reported it.
#[derive(Debug)]
struct Kept {
    /// Locked until the platform reports otherwise: the first run starts before its first report.
    locked: AtomicBool,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            locked: AtomicBool::new(true),
        }
    }
}

/// What the service keeps across its runs: its backends, the capability that reaches the UI
/// thread (the session lock). A clone shares them.
#[derive(Debug, Clone)]
pub struct PadConfig {
    backends: Option<Backends>,
    ui: Ui,
    kept: Arc<Kept>,
}

impl PadConfig {
    /// The config for `backends`, which a test gives its own controllers and compositor;
    /// `ui` reports the session lock.
    #[must_use]
    pub fn new(backends: Backends, ui: Ui) -> Self {
        Self::with(Some(backends), ui)
    }

    /// The machine's backends, or the test session's (see [`Backends`]); without any, the service
    /// is unavailable, not configured.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        Self::with(
            Backends::from_environment(|name| std::env::var_os(name)),
            ui,
        )
    }

    fn with(backends: Option<Backends>, ui: Ui) -> Self {
        Self {
            backends,
            ui,
            kept: Arc::default(),
        }
    }

    /// The states the lock goes through from now on. A run's watch ends with its channel.
    fn follow_lock(&self) -> mpsc::UnboundedReceiver<LockState> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let kept = Arc::clone(&self.kept);
        self.ui.tell(move |platform| {
            platform.watch_lock(Box::new(move |state| {
                kept.locked.store(is_locked(state), Ordering::Relaxed);
                if sender.send(state).is_ok() {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }));
        });
        receiver
    }
}

/// Whether the session is locking or locked.
fn is_locked(state: LockState) -> bool {
    matches!(state, LockState::Locking | LockState::Locked)
}

/// The pad service.
///
/// A run watches the device directory, opens every game controller in it and each one that
/// appears, and reads them; their presses become [`Event`](crate::Event)s, the wheel and desktop
/// mode its [`PadState`]. It has a timer only while something is due: a PS button held towards the
/// long press, a D-pad key repeating, a stick moving the pointer.
///
/// Fails with:
///
/// - [`Error::NoDirectory`] when the device directory is missing:
///   [`Recovery::Unavailable`](atria_core::Recovery), until it exists;
/// - [`Error::NotConfigured`] in a test session without controllers: unavailable for good;
/// - [`Error::Watch`] when watching it fails: [`Recovery::Retry`](atria_core::Recovery);
/// - [`Error::List`] when listing it fails: [`Recovery::Retry`](atria_core::Recovery).
///
/// A controller that can't be opened, read, or grabbed is logged and skipped; it doesn't end the
/// run.
#[derive(Debug)]
pub struct Pad {
    backends: Backends,
    controllers: Devices,
    machine: Machine,
    lock: mpsc::UnboundedReceiver<LockState>,
    locked: bool,
    grabbed: bool,
    /// The virtual pointer and keyboard, present while desktop mode is on.
    pointer: Option<Virtual>,
    desktop: Desktop,
}

impl Service for Pad {
    const NAME: &'static str = "pad";
    type Config = PadConfig;
    type State = PadState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<PadView>()
            .action(Self::close_wheel)
            .activity::<PadPointer>()
            .activity::<PadKeysToShell>()
            .activity::<PadGrab>()
            .event::<events::KeyPressed>()
            .event::<events::ButtonChanged>()
            .event::<events::WheelChanged>();
    }

    async fn start(config: &PadConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let backends = config.backends.clone().ok_or(Error::NotConfigured)?;
        // the watch reports the lock at once; until then the pad counts as locked
        let lock = config.follow_lock();
        let locked = config.kept.locked.load(Ordering::Relaxed);
        let (controllers, found) = Devices::open(&backends.controllers).await?;
        let mut pad = Self {
            backends,
            controllers,
            machine: Machine::default(),
            lock,
            locked,
            grabbed: false,
            pointer: None,
            desktop: Desktop::Off,
        };
        let now = Instant::now();
        pad.machine.lock(locked, now);
        pad.apply(found, now, ctx);
        // the shell has the keys while a window places `PadKeysToShell`
        pad.machine.keys_to(KeysTo::Apps, &mut Out::default());
        pad.publish(ctx);
        Ok(pad)
    }

    /// The controllers and the lock, always; the timer while the machine has a deadline; the
    /// virtual devices' connection while they exist; the devices while a counting window places
    /// `PadPointer` and the session isn't locked; the grab while one places `PadGrab` and the
    /// session isn't locked; where the keys go while one places
    /// `PadKeysToShell`; the wheel's event while it is open, so that its end is told whenever it
    /// comes, the run's end included.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events(
            "controllers",
            |pad| &mut pad.controllers,
            Self::controllers_changed,
        )
        .events("lock", |pad| &mut pad.lock, Self::lock_changed)
        .at("deadline", self.machine.next_deadline(), Self::tick);
        if self.pointer.is_some() {
            work.events(
                "pointer-events",
                |pad| &mut pad.pointer,
                Self::pointer_events,
            );
        }
        if self.machine.wheel().is_some() {
            work.hold("wheel", Self::wheel_opened, Self::wheel_closed);
        }
        if needs.placed::<PadPointer>().is_some() && !self.locked {
            work.hold("pointer", Self::make_pointer, Self::end_pointer);
        }
        if needs.placed::<PadGrab>().is_some() && !self.locked {
            work.hold("grab", Self::grab, Self::release);
        }
        if needs.placed::<PadKeysToShell>().is_some() {
            work.hold("keys-to-shell", Self::keys_to_shell, Self::keys_to_apps);
        }
        work
    }

    fn retry_when(config: &PadConfig, _cause: &Error) -> RetryWhen {
        match &config.backends {
            Some(backends) => RetryWhen::directory(backends.controllers.directory()),
            // the environment doesn't change under a running shell
            None => RetryWhen::never(),
        }
    }
}

impl Pad {
    /// A controller that stays with another program is logged, and no call waits for it.
    fn grab(&mut self, ctx: &mut Ctx<Self>) {
        self.set_grab(true, ctx);
    }

    fn release(&mut self, ctx: &mut Ctx<Self>) {
        self.set_grab(false, ctx);
    }

    fn set_grab(&mut self, grabbed: bool, ctx: &mut Ctx<Self>) {
        self.grabbed = grabbed;
        self.controllers.set_grab(grabbed);
        self.publish(ctx);
    }

    fn close_wheel(&mut self, _: CloseWheel, ctx: &mut Ctx<Self>) {
        self.machine.close_wheel(Instant::now());
        self.publish(ctx);
    }

    fn controllers_changed(
        &mut self,
        changes: Result<Vec<Change>, Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.apply(changes?, Instant::now(), ctx);
        self.publish(ctx);
        Ok(())
    }

    fn tick(&mut self, ctx: &mut Ctx<Self>) {
        let mut out = Out::default();
        self.machine.tick(Instant::now(), &mut out);
        self.flush(out, ctx);
        self.publish(ctx);
    }

    /// The session starts locking or is unlocked. A lock closes the wheel and gives the
    /// controllers back; the virtual devices end with the work that declared them.
    fn lock_changed(&mut self, state: LockState, ctx: &mut Ctx<Self>) {
        self.locked = is_locked(state);
        self.machine.lock(self.locked, Instant::now());
        self.publish(ctx);
    }

    fn pointer_events(&mut self, result: Result<(), Desktop>, ctx: &mut Ctx<Self>) {
        self.pointer_ended(result);
        self.publish(ctx);
    }

    /// Makes the virtual devices. A failure shows as the state's desktop, until the pointer is
    /// placed anew.
    async fn make_pointer(&mut self, ctx: &mut Ctx<Self>) {
        let created = match &self.backends.compositor {
            Some(socket) => match timeout(CONNECT, Virtual::connect(socket)).await {
                Ok(created) => created,
                Err(_elapsed) => Err(Desktop::failed(
                    DesktopFailure::Other,
                    "the compositor didn't answer",
                )),
            },
            None => Err(Desktop::failed(
                DesktopFailure::Other,
                "no Wayland display to connect to",
            )),
        };
        match created {
            Ok(virtual_devices) => {
                debug!("desktop mode on");
                self.pointer = Some(virtual_devices);
                self.desktop = Desktop::On;
                let mut out = Out::default();
                self.machine.set_pointer(true, Instant::now(), &mut out);
                self.flush(out, ctx);
            }
            Err(failed) => {
                warn!(?failed, "can't make the virtual pointer and keyboard");
                self.desktop = failed;
            }
        }
        self.publish(ctx);
    }

    /// Releases what the virtual devices hold, then destroys them: a button release that goes
    /// out in one batch with its device's destruction is dropped by the compositor.
    async fn end_pointer(&mut self, ctx: &mut Ctx<Self>) {
        let mut out = Out::default();
        self.machine.set_pointer(false, Instant::now(), &mut out);
        self.flush(out, ctx);
        if let Some(virtual_devices) = self.pointer.take() {
            virtual_devices.close().await;
        }
        self.desktop = Desktop::Off;
        self.publish(ctx);
    }

    fn keys_to_shell(&mut self, ctx: &mut Ctx<Self>) {
        self.route(KeysTo::Shell, ctx);
    }

    fn keys_to_apps(&mut self, ctx: &mut Ctx<Self>) {
        self.route(KeysTo::Apps, ctx);
    }

    fn route(&mut self, keys_to: KeysTo, ctx: &mut Ctx<Self>) {
        let mut out = Out::default();
        self.machine.keys_to(keys_to, &mut out);
        self.flush(out, ctx);
        self.publish(ctx);
    }

    fn wheel_opened(&mut self, ctx: &mut Ctx<Self>) {
        ctx.emit(events::WheelChanged { open: true });
    }

    fn wheel_closed(&mut self, ctx: &mut Ctx<Self>) {
        ctx.emit(events::WheelChanged { open: false });
    }

    fn apply(&mut self, changes: Vec<Change>, now: Instant, ctx: &mut Ctx<Self>) {
        let mut out = Out::default();
        for change in changes {
            match change {
                Change::Added(id, description) => self.machine.add(id, &description),
                Change::Input(id, events) => self.machine.input(id, &events, now, &mut out),
                Change::Removed(id) => self.machine.remove(id, now, &mut out),
            }
        }
        self.flush(out, ctx);
    }

    /// Tells the handlers the events and writes the virtual devices' events. Devices that can't be
    /// written fail desktop mode.
    fn flush(&mut self, out: Out, ctx: &mut Ctx<Self>) {
        for event in out.events {
            events::tell(event, ctx);
        }
        if out.desktop.is_empty() {
            return;
        }
        let Some(virtual_devices) = &mut self.pointer else {
            return;
        };
        if let Err(failed) = virtual_devices.write(&out.desktop) {
            self.pointer_ended(Err(failed));
        }
    }

    /// The virtual devices' connection ended or failed: desktop mode fails with `result`'s error.
    fn pointer_ended(&mut self, result: Result<(), Desktop>) {
        let Err(failed) = result else {
            return;
        };
        warn!(?failed, "lost the virtual pointer and keyboard");
        self.pointer = None;
        // what they would release is gone with them
        self.machine
            .set_pointer(false, Instant::now(), &mut Out::default());
        self.desktop = failed;
    }

    fn publish(&self, ctx: &mut Ctx<Self>) {
        ctx.publish(PadState {
            controllers: self.machine.controllers(),
            layout: self.machine.layout(),
            wheel: self.machine.wheel(),
            desktop: self.desktop.clone(),
            grabbed: self.grabbed,
        });
    }
}

impl Drop for Pad {
    /// A run that ends with a button or key held releases it before the devices go; whether the
    /// compositor lets go of a destroyed device's buttons itself isn't relied on.
    fn drop(&mut self) {
        let mut out = Out::default();
        self.machine.set_pointer(false, Instant::now(), &mut out);
        if let Some(virtual_devices) = &mut self.pointer {
            // the run is ending: a connection that fails here is gone with the devices
            let _written = virtual_devices.write(&out.desktop);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::HashMap;
    use std::path::Path;

    use atria_core::actor::{Demand, Needs};
    use atria_core::definition::{Demanded, Service as _, check_generated};
    use atria_core::{Recover as _, Recovery, UnavailableReason};
    use tempfile::TempDir;

    use super::*;
    use crate::codes::{BTN_MODE, BTN_SOUTH, EV_KEY};
    use crate::description::tests::dualsense;
    use crate::event::RawEvent;
    use crate::{ControllerId, events};

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        let vars: HashMap<_, _> = pairs.iter().copied().collect();
        move |name| vars.get(name).map(OsString::from)
    }

    /// A pad on an empty directory of fake controllers, and a UI thread that drops what it's asked;
    /// the first lock report is made by hand: unlocked.
    async fn started(directory: &TempDir) -> (Pad, Ctx<Pad>) {
        let backends = Backends {
            controllers: Controllers::Sockets(directory.path().to_owned()),
            compositor: None,
        };
        let mut ctx = Ctx::detached();
        let mut pad = Pad::start(&PadConfig::new(backends, Ui::new(drop)), &mut ctx)
            .await
            .unwrap();
        assert!(pad.locked, "locked until the first report");
        pad.lock_changed(LockState::Unlocked, &mut ctx);
        (pad, ctx)
    }

    fn needs(pointer: bool, keys_to_shell: bool) -> Needs<Pad> {
        let mut needs = Needs::default();
        if pointer {
            needs = needs.place(PadPointer);
        }
        if keys_to_shell {
            needs = needs.place(PadKeysToShell);
        }
        needs
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Pad::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn the_machines_devices_are_the_default_outside_a_session() {
        assert_eq!(
            Backends::from_environment(env(&[])),
            Some(Backends {
                controllers: Controllers::Evdev,
                compositor: None
            })
        );
        assert_eq!(
            Backends::from_environment(env(&[
                ("WAYLAND_DISPLAY", "wayland-1"),
                ("XDG_RUNTIME_DIR", "/run/user/1000")
            ])),
            Some(Backends {
                controllers: Controllers::Evdev,
                compositor: Some("/run/user/1000/wayland-1".into())
            })
        );
    }

    #[test]
    fn a_test_names_its_controllers_and_the_session_gives_the_compositor() {
        let named = Backends::from_environment(env(&[
            (CONTROLLERS, "/s/runtime/input"),
            (HEADLESS, "/s"),
            ("XDG_RUNTIME_DIR", "/s/runtime"),
            ("WAYLAND_DISPLAY", "wayland-1"),
        ]));
        assert_eq!(
            named,
            Some(Backends {
                controllers: Controllers::Sockets("/s/runtime/input".into()),
                compositor: Some("/s/runtime/wayland-1".into()),
            })
        );
    }

    #[test]
    fn the_headless_session_never_falls_back_to_the_machine() {
        let inside = [
            (HEADLESS, "/s"),
            ("XDG_RUNTIME_DIR", "/s/runtime"),
            ("WAYLAND_DISPLAY", "wayland-1"),
        ];
        assert_eq!(Backends::from_environment(env(&[(HEADLESS, "/s")])), None);
        // no controller directory
        assert_eq!(Backends::from_environment(env(&inside)), None);
        // the user's own display
        assert_eq!(
            Backends::from_environment(env(&[
                (HEADLESS, "/s"),
                (CONTROLLERS, "/s/runtime/input"),
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("WAYLAND_DISPLAY", "wayland-1"),
            ])),
            None
        );
    }

    #[tokio::test]
    async fn without_backends_the_service_is_unavailable_not_configured() {
        let mut ctx = Ctx::detached();
        let config = PadConfig::with(None, Ui::new(drop));
        let error = Pad::start(&config, &mut ctx).await.unwrap_err();
        assert_matches!(error, Error::NotConfigured);
        assert_eq!(error.recovery(), Recovery::Unavailable);
        assert_eq!(
            error.unavailable_reason(),
            Some(UnavailableReason::NotConfigured)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_handler_is_a_method_and_its_events_settle_into_the_ctx() {
        let directory = TempDir::new().unwrap();
        let (mut pad, mut ctx) = started(&directory).await;
        let id = ControllerId(1);
        let down = |code| vec![RawEvent::new(EV_KEY, code, 1), RawEvent::REPORT];

        pad.apply(
            vec![
                Change::Added(id, dualsense()),
                Change::Input(id, down(BTN_SOUTH)),
            ],
            Instant::now(),
            &mut ctx,
        );
        pad.publish(&mut ctx);
        assert_eq!(ctx.published().controllers.len(), 1);
        assert_eq!(
            ctx.emitted::<events::ButtonChanged>().collect::<Vec<_>>(),
            [&events::ButtonChanged {
                button: crate::Button::Cross,
                pressed: true
            }]
        );
        assert_eq!(
            ctx.emitted::<events::KeyPressed>().collect::<Vec<_>>(),
            [&events::KeyPressed {
                key: crate::Key::Confirm
            }]
        );

        // the PS button, held 0.4 s, opens the wheel; the shell closes it
        pad.apply(
            vec![Change::Input(id, down(BTN_MODE))],
            Instant::now(),
            &mut ctx,
        );
        tokio::time::advance(Duration::from_millis(400)).await;
        pad.tick(&mut ctx);
        assert!(ctx.published().wheel.is_some());
        pad.close_wheel(CloseWheel, &mut ctx);
        assert_eq!(ctx.published().wheel, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lock_closes_the_wheel_and_gives_the_controllers_back() {
        let directory = TempDir::new().unwrap();
        let (mut pad, mut ctx) = started(&directory).await;
        let id = ControllerId(1);
        pad.apply(
            vec![
                Change::Added(id, dualsense()),
                Change::Input(id, vec![RawEvent::new(EV_KEY, BTN_MODE, 1)]),
            ],
            Instant::now(),
            &mut ctx,
        );
        tokio::time::advance(Duration::from_millis(400)).await;
        pad.tick(&mut ctx);
        assert!(ctx.published().wheel.is_some());

        pad.lock_changed(LockState::Locking, &mut ctx);
        assert!(pad.locked);
        assert_eq!(ctx.published().wheel, None);
        pad.lock_changed(LockState::Unlocked, &mut ctx);
        assert!(!pad.locked);
        pad.lock_changed(LockState::Refused, &mut ctx);
        assert!(!pad.locked, "a refused lock locks nothing");
    }

    #[tokio::test(start_paused = true)]
    async fn work_follows_the_needs_and_the_state() {
        let directory = TempDir::new().unwrap();
        let (mut pad, mut ctx) = started(&directory).await;
        let always = ["controllers", "lock"];
        let pointer = "pointer[()](held, ())";
        let keys = "keys-to-shell[()](held, ())";
        let table = [
            (needs(false, false), vec![]),
            (needs(true, false), vec![pointer]),
            (needs(false, true), vec![keys]),
            (needs(true, true), vec![pointer, keys]),
        ];
        for (needs, extra) in &table {
            let mut expected: Vec<String> = always.map(str::to_owned).to_vec();
            expected.extend(extra.iter().map(|&item| item.to_owned()));
            assert_eq!(pad.work(needs).described(), expected);
        }

        // the grab is held while placed and the session is unlocked
        let grab = Needs::default().place(PadGrab);
        assert_eq!(
            pad.work(&grab).described(),
            ["controllers", "lock", "grab[()](held, ())"]
        );
        pad.lock_changed(LockState::Locked, &mut ctx);
        assert_eq!(pad.work(&grab).described(), ["controllers", "lock"]);
        pad.lock_changed(LockState::Unlocked, &mut ctx);

        // a button held towards the long press is due at its end, and the open wheel is held
        let id = ControllerId(1);
        pad.apply(
            vec![
                Change::Added(id, dualsense()),
                Change::Input(id, vec![RawEvent::new(EV_KEY, BTN_MODE, 1)]),
            ],
            Instant::now(),
            &mut ctx,
        );
        assert_eq!(
            pad.work(&needs(false, false)).described(),
            ["controllers", "lock", "deadline(at)"]
        );
        tokio::time::advance(Duration::from_millis(400)).await;
        pad.tick(&mut ctx);
        assert_eq!(
            pad.work(&needs(false, false)).described(),
            ["controllers", "lock", "wheel[()](held, ())"]
        );

        // a lock ends the virtual devices
        pad.lock_changed(LockState::Locked, &mut ctx);
        assert_eq!(
            pad.work(&needs(true, false)).described(),
            ["controllers", "lock"]
        );
    }

    #[test]
    fn what_the_windows_place_is_the_services_demand() {
        let definition = Pad::definition();
        let mut demanded = Demanded::default();
        demanded.call("Pad", "activity-pad-pointer", Vec::new(), 1.0);
        demanded.call("Pad", "activity-pad-keys-to-shell", Vec::new(), 1.0);
        demanded.call("Pad", "activity-pad-grab", Vec::new(), 1.0);
        let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
        assert!(demand.placed::<PadPointer>().is_some());
        assert!(demand.placed::<PadKeysToShell>().is_some());
        assert!(demand.placed::<PadGrab>().is_some());
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default()
        );
    }
}
