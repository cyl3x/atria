//! A systemd watchdog that exists only while the session is locked.
//!
//! A UI thread that hangs while locked leaves a screen that draws nothing and takes no keys, and
//! systemd sees a healthy process. Once the lock service asks for it
//! ([`Platform::watchdog_while_locked`](atria_core::ui::Platform::watchdog_while_locked)), the
//! shell arms the unit's watchdog at runtime while locked
//! (`WATCHDOG_USEC` in `sd_notify`, so the unit has no `WatchdogSec=` and nothing wakes an unlocked
//! shell) and pings it from the UI thread's event loop; systemd kills and restarts a shell that
//! stops pinging, and the restart locks again (the marker). Without `NOTIFY_SOCKET` (not under
//! systemd) nothing happens.
//!
//! The ping needs both threads alive: a services runtime that hangs (it unlocks through the
//! lock service) leaves a lock nobody can open, so while armed a task on the services runtime
//! counts beats, and the UI thread pings only when the count moved since its last ping.
//!
//! The unit's restart delay grows with each restart and systemd never resets the count on its
//! own, so a shell that has run for [`STABLE_AFTER`] tells systemd to reset it.

use std::cell::{Cell, RefCell};
use std::io;
use std::ops::ControlFlow;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use atria_wayland::Handle;
use slint::{Timer, TimerMode};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

/// How long systemd waits for a ping before it kills the shell.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How often the UI thread pings: a third of the timeout, so a late tick doesn't trigger it.
const PING_EVERY: Duration = Duration::from_secs(5);

/// How often the services runtime beats: twice in every ping interval, so one late beat doesn't
/// stop a ping.
const BEAT_EVERY: Duration = Duration::from_millis(2500);

/// How long the shell runs before its restarts count as a thing of the past.
const STABLE_AFTER: Duration = Duration::from_secs(30);
const RESET_RESTARTS: &str = "RESTART_RESET=1";

/// The systemd notification socket of this process, if it has one.
#[derive(Debug, Clone)]
struct Notifier {
    path: String,
}

impl Notifier {
    fn from_env() -> Option<Self> {
        let path = std::env::var("NOTIFY_SOCKET").ok()?;
        (!path.is_empty()).then_some(Self { path })
    }

    fn send(&self, message: &str) -> io::Result<()> {
        let address = match self.path.strip_prefix('@') {
            Some(name) => SocketAddr::from_abstract_name(name)?,
            None => SocketAddr::from_pathname(&self.path)?,
        };
        UnixDatagram::unbound()?.send_to_addr(message.as_bytes(), &address)?;
        Ok(())
    }
}

/// Once, after [`STABLE_AFTER`], tells systemd to reset the unit's restart counter, so the next
/// crash restarts quickly again. One wakeup per process, none without `NOTIFY_SOCKET`. UI thread
/// only: the timer is Slint's.
pub(crate) fn reset_restarts_when_stable() {
    if let Some(notifier) = Notifier::from_env() {
        Timer::single_shot(STABLE_AFTER, move || notify(&notifier, RESET_RESTARTS));
    }
}

/// The services runtime's proof of life: a task on it counts beats, and [`Liveness::alive`] says
/// whether it counted since the last ask.
struct Liveness {
    beats: Arc<AtomicU64>,
    seen: Cell<u64>,
    beating: JoinHandle<()>,
}

impl Liveness {
    /// Starts counting on `tasks`, one beat every `period`.
    fn start(tasks: &tokio::runtime::Handle, period: Duration) -> Self {
        let beats = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&beats);
        let beating = tasks.spawn(async move {
            let mut ticks = tokio::time::interval(period);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // the first tick is at once: only a beat that came after the start proves anything
            ticks.tick().await;
            loop {
                ticks.tick().await;
                counted.fetch_add(1, Ordering::Relaxed);
            }
        });
        Self {
            beats,
            seen: Cell::new(0),
            beating,
        }
    }

    /// Whether a beat came since the last call.
    fn alive(&self) -> bool {
        let now = self.beats.load(Ordering::Relaxed);
        self.seen.replace(now) != now
    }
}

impl Drop for Liveness {
    fn drop(&mut self) {
        self.beating.abort();
    }
}

/// Pings systemd when the services runtime is alive.
fn ping_if_alive(notifier: &Notifier, liveness: &Liveness) {
    if liveness.alive() {
        notify(notifier, PING);
    } else {
        warn!("the services runtime beat no more: not pinging the watchdog");
    }
}

/// Arms and disarms the watchdog as the session locks and unlocks. UI thread only: the timer is
/// Slint's.
pub(crate) struct Watchdog {
    notifier: Option<Notifier>,
    /// The services runtime that must stay alive for the pings.
    tasks: tokio::runtime::Handle,
    /// The pinging timer while armed. Dropping it drops its callback and with it the services
    /// runtime's beat: a stopped timer would keep both.
    armed: RefCell<Option<Timer>>,
    /// Whether it follows the lock already.
    following: Cell<bool>,
}

impl std::fmt::Debug for Watchdog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watchdog")
            .field("armed", &self.armed.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl Watchdog {
    /// A watchdog whose pings also need the runtime `tasks` runs on.
    pub(crate) fn from_env(tasks: tokio::runtime::Handle) -> Self {
        Self::with(Notifier::from_env(), tasks)
    }

    fn with(notifier: Option<Notifier>, tasks: tokio::runtime::Handle) -> Self {
        Self {
            notifier,
            tasks,
            armed: RefCell::new(None),
            following: Cell::new(false),
        }
    }

    /// Arms the watchdog while `platform`'s lock is held, from now on; once, however often asked.
    pub(crate) fn follow_lock(self: &Rc<Self>, platform: &Handle) {
        if self.notifier.is_none() || self.following.replace(true) {
            return;
        }
        let watchdog = Rc::downgrade(self);
        platform.watch_lock(move |state| {
            let Some(watchdog) = watchdog.upgrade() else {
                return ControlFlow::Break(());
            };
            watchdog.set_armed(state.is_held());
            ControlFlow::Continue(())
        });
        self.set_armed(platform.lock_state().is_held());
    }

    fn set_armed(&self, armed: bool) {
        if armed {
            self.arm();
        } else {
            self.disarm();
        }
    }

    /// Starts pinging, from now until [`disarm`](Self::disarm). Does nothing when armed already.
    fn arm(&self) {
        let Some(notifier) = self
            .notifier
            .clone()
            .filter(|_| self.armed.borrow().is_none())
        else {
            return;
        };
        notify(&notifier, &arm_message());
        let liveness = Liveness::start(&self.tasks, BEAT_EVERY);
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, PING_EVERY, move || {
            ping_if_alive(&notifier, &liveness);
        });
        *self.armed.borrow_mut() = Some(timer);
        debug!("watchdog armed while locked");
    }

    /// Stops pinging and tells systemd to stop waiting for it. Does nothing when not armed.
    fn disarm(&self) {
        let Some(notifier) = &self.notifier else {
            return;
        };
        if self.armed.borrow_mut().take().is_none() {
            return;
        }
        notify(notifier, DISARM);
        debug!("watchdog disarmed");
    }
}

const PING: &str = "WATCHDOG=1";
const DISARM: &str = "WATCHDOG_USEC=0";

fn arm_message() -> String {
    format!("WATCHDOG_USEC={}\n{PING}", TIMEOUT.as_micros())
}

fn notify(notifier: &Notifier, message: &str) {
    if let Err(error) = notifier.send(message) {
        warn!(
            error = &error as &dyn std::error::Error,
            socket = notifier.path,
            "not reaching systemd's notification socket"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket() -> (tempfile::TempDir, UnixDatagram, Notifier) {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("notify");
        let receiver = UnixDatagram::bind(&path).expect("binding");
        receiver
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("a timeout");
        let notifier = Notifier {
            path: path.to_string_lossy().into_owned(),
        };
        (dir, receiver, notifier)
    }

    fn received(receiver: &UnixDatagram) -> String {
        let mut buffer = [0_u8; 128];
        let length = receiver.recv(&mut buffer).expect("a datagram");
        String::from_utf8_lossy(buffer.get(..length).expect("in bounds")).into_owned()
    }

    /// A runtime nothing drives, for a watchdog whose beat the test doesn't read.
    fn idle_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
    }

    #[test]
    fn arming_sets_the_timeout_and_pings_once() {
        let (_dir, receiver, notifier) = socket();
        let runtime = idle_runtime();
        let watchdog = Watchdog::with(Some(notifier), runtime.handle().clone());
        watchdog.arm();
        assert_eq!(received(&receiver), "WATCHDOG_USEC=15000000\nWATCHDOG=1");
        watchdog.arm();
        watchdog.disarm();
        assert_eq!(
            received(&receiver),
            "WATCHDOG_USEC=0",
            "arming twice sent nothing"
        );
        watchdog.disarm();
        receiver
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("a timeout");
        assert!(
            receiver.recv(&mut [0_u8; 8]).is_err(),
            "disarming twice sent nothing"
        );
    }

    /// Waits for a beat that no [`Liveness::alive`] has taken yet.
    fn beats_within(liveness: &Liveness, wait: Duration) -> bool {
        let deadline = std::time::Instant::now() + wait;
        while std::time::Instant::now() < deadline {
            if liveness.beats.load(Ordering::Relaxed) != liveness.seen.get() {
                return true;
            }
            std::thread::park_timeout(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_hung_services_runtime_stops_the_pings() {
        let (_dir, receiver, notifier) = socket();
        // a runtime the test drives by hand: it runs only while a task blocks on it
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let handle = runtime.handle().clone();
        let thread = std::thread::spawn(move || runtime.block_on(async { stopped.await.ok() }));
        let liveness = Liveness::start(&handle, Duration::from_millis(10));
        assert!(beats_within(&liveness, Duration::from_secs(5)), "it beats");
        ping_if_alive(&notifier, &liveness);
        assert_eq!(received(&receiver), "WATCHDOG=1");

        // the runtime's one thread blocks inside a task, as a hung service would
        let (blocked, is_blocked) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        handle.spawn(async move {
            blocked.send(()).expect("the test waits");
            released.recv().expect("the test releases");
        });
        is_blocked.recv().expect("the task blocks the runtime");
        liveness.alive();
        std::thread::park_timeout(Duration::from_millis(200));
        receiver
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("a timeout");
        ping_if_alive(&notifier, &liveness);
        assert!(
            receiver.recv(&mut [0_u8; 8]).is_err(),
            "a runtime that beat no more got a ping"
        );

        release.send(()).expect("releasing");
        assert!(
            beats_within(&liveness, Duration::from_secs(5)),
            "it beats again"
        );
        stop.send(()).expect("the runtime thread waits");
        thread.join().expect("the runtime thread");
    }

    #[test]
    fn disarming_ends_the_services_runtimes_beat() {
        let (_dir, receiver, notifier) = socket();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let handle = runtime.handle().clone();
        let thread = std::thread::spawn(move || runtime.block_on(async { stopped.await.ok() }));
        let watchdog = Watchdog::with(Some(notifier), handle.clone());
        watchdog.arm();
        assert_eq!(received(&receiver), "WATCHDOG_USEC=15000000\nWATCHDOG=1");
        assert_eq!(handle.metrics().num_alive_tasks(), 1, "armed, it beats");
        watchdog.disarm();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while handle.metrics().num_alive_tasks() > 0 && std::time::Instant::now() < deadline {
            std::thread::park_timeout(Duration::from_millis(5));
        }
        assert_eq!(
            handle.metrics().num_alive_tasks(),
            0,
            "a disarmed watchdog left the beat running"
        );
        stop.send(()).expect("the runtime thread waits");
        thread.join().expect("the runtime thread");
    }

    #[test]
    fn a_stable_shell_resets_the_restart_counter() {
        let (_dir, receiver, notifier) = socket();
        notify(&notifier, RESET_RESTARTS);
        assert_eq!(received(&receiver), "RESTART_RESET=1");
    }

    #[test]
    fn without_a_socket_nothing_happens() {
        let runtime = idle_runtime();
        let watchdog = Watchdog::with(None, runtime.handle().clone());
        watchdog.arm();
        watchdog.disarm();
        assert!(watchdog.armed.borrow().is_none());
    }
}
