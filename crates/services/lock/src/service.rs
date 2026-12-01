//! The [`Lock`] service: the lock's state machine, the authentication methods' helpers, and what
//! logind asks of the session.
//!
//! **What holds the actor up:** a marker write waits for its thread at most 500 ms per change; a
//! line to a helper is one short write to a pipe it reads at once, bounded to a second; logind's
//! inhibitor is one call, bounded by the bus's 5 s timeout, made when the machine wakes. The
//! connection to logind, the compositor's lock and every helper's start run on tasks of their own.

use std::ops::ControlFlow;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use atria_core::actor::{
    Attempt, Ctx, Done, Failure, Needs, ProcessEvent, RetryWhen, Service, Surface, Work,
};
use atria_core::ui::{LockScreen, LockState as CompositorLock, Ui};
use atria_core::{Process, ProcessError, Secret, error_chain};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};
use tracing::{debug, error, info, warn};

use crate::driver::{Driver, WRITE_PATIENCE, answer_line};
use crate::helper::{self, MethodEnd};
use crate::logind::{Event, Logind, Source};
use crate::marker::Marker;
use crate::methods::{MethodSpec, Timing};
use crate::milestones::{Milestones, Trigger};
use crate::view::{Answer, Lock as LockAction, LockFailureReason, LockView, failure_of};
use crate::{Error, LockPhase, LockState};

/// How long the sleep inhibitor is held after the compositor locked while a lock window hasn't
/// drawn: logind waits for it at most `InhibitDelayMaxSec`, five seconds by default.
const LOCK_SCREEN_BOUND: Duration = Duration::from_secs(2);

/// How long the start waits for the UI thread to report the compositor's lock.
const PLATFORM_PATIENCE: Duration = Duration::from_secs(5);

/// The longest wait between two tries to reach logind.
const LONGEST_LOGIND_WAIT: Duration = Duration::from_secs(60);

/// Where the service finds what it reads and writes. Explicit, so that a test can't reach the
/// real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the bus logind is on; `None` doesn't listen to logind.
    pub system_bus: Option<String>,
    /// The file that exists while the session is locked, for a restarted shell to lock again;
    /// `None` keeps none.
    pub marker: Option<PathBuf>,
    /// When the process started: the "locked again" milestone is logged relative to it.
    pub started: std::time::Instant,
}

/// Where a config's methods come from.
#[derive(Debug, Clone)]
enum MethodsAt {
    Given(Vec<MethodSpec>),
    /// Set once, when the shell is built and its settings are known.
    Later(Arc<OnceLock<Vec<MethodSpec>>>),
}

/// What the service keeps across its runs: its backends, the methods, and the way to the
/// compositor's lock.
#[derive(Debug, Clone)]
pub struct LockConfig {
    backends: Backends,
    helper: PathBuf,
    methods: MethodsAt,
    timing: Timing,
    service_dirs: Vec<PathBuf>,
    ui: Ui,
}

/// The directories PAM reads service files from, where `/etc/pam.d` is the usual one.
const SERVICE_DIRS: [&str; 3] = ["/etc/pam.d", "/usr/lib/pam.d", "/usr/etc/pam.d"];

impl LockConfig {
    /// The machine's own: the system bus at `$DBUS_SYSTEM_BUS_ADDRESS` or the standard address,
    /// the helper beside this process's executable, and `marker`, the runtime directory's file.
    /// The methods are the default one until [`set_methods`](Self::set_methods) says which
    /// ([`methods::from_settings`](crate::methods::from_settings)). `started` is when the process
    /// did.
    #[must_use]
    pub fn system(ui: Ui, marker: Option<PathBuf>, started: std::time::Instant) -> Self {
        let helper = std::env::current_exe()
            .ok()
            .and_then(|exe| {
                exe.parent()
                    .map(|directory| directory.join(helper::PROGRAM))
            })
            .unwrap_or_else(|| PathBuf::from(helper::PROGRAM));
        let mut config = Self::new(
            Backends {
                system_bus: Some(atria_dbus::system_bus_address()),
                marker,
                started,
            },
            helper,
            Vec::new(),
            ui,
        );
        config.methods = MethodsAt::Later(Arc::default());
        config
    }

    /// Sets the methods of a config made by [`system`](Self::system), once; copies of the config
    /// share them. Later calls, and calls on any other config, change nothing.
    pub fn set_methods(&self, methods: Vec<MethodSpec>) {
        if let MethodsAt::Later(cell) = &self.methods {
            // set once: the first answer stands
            let _kept = cell.set(methods);
        }
    }

    fn methods(&self) -> Vec<MethodSpec> {
        match &self.methods {
            MethodsAt::Given(methods) => methods.clone(),
            MethodsAt::Later(cell) => cell
                .get()
                .cloned()
                .unwrap_or_else(|| vec![MethodSpec::password()]),
        }
    }

    /// For `backends`, with `methods` run by `helper`.
    #[must_use]
    pub fn new(backends: Backends, helper: PathBuf, methods: Vec<MethodSpec>, ui: Ui) -> Self {
        Self {
            backends,
            helper,
            methods: MethodsAt::Given(methods),
            timing: Timing::default(),
            service_dirs: SERVICE_DIRS.iter().map(PathBuf::from).collect(),
            ui,
        }
    }

    /// The same, with other waits than a shell has: for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// The same, with PAM service files looked for in `service_dirs` instead of the system's:
    /// for tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_service_dirs(mut self, service_dirs: Vec<PathBuf>) -> Self {
        self.service_dirs = service_dirs;
        self
    }

    fn service_file(&self, service: &str) -> Option<PathBuf> {
        self.service_dirs
            .iter()
            .map(|directory| directory.join(service))
            .find(|file| file.is_file())
    }

    /// Whether a method can run: its PAM service is installed and, for a passive one, no
    /// `pam_faillock` is in its stack, which would count its refusals toward locking the
    /// password out.
    fn runnable(&self, spec: &MethodSpec) -> Result<(), String> {
        if self.service_file(&spec.service).is_none() {
            return Err(format!("PAM has no service {}", spec.service));
        }
        if spec.passive && self.names_faillock(&spec.service, 0) {
            return Err(format!(
                "the PAM stack of {} uses pam_faillock, which counts this method's failures toward \
                 locking the password out: use a stack without it",
                spec.service
            ));
        }
        Ok(())
    }

    /// Whether the stack of `service`, or one it includes, names `pam_faillock`.
    fn names_faillock(&self, service: &str, depth: u8) -> bool {
        const INCLUDE_DEPTH: u8 = 4;
        let Some(text) = self
            .service_file(service)
            .and_then(|file| std::fs::read_to_string(file).ok())
        else {
            return false;
        };
        text.lines().any(|line| {
            let code = line.split('#').next().unwrap_or_default();
            let mut words = code.split_whitespace();
            let included = match words.next() {
                Some("@include") => words.next(),
                Some(_) if matches!(words.next(), Some("include" | "substack")) => words.next(),
                _ => None,
            };
            code.contains("pam_faillock")
                || included.is_some_and(|name| {
                    !name.contains('/')
                        && depth < INCLUDE_DEPTH
                        && self.names_faillock(name, depth + 1)
                })
        })
    }

    /// Whether a lock made now could be unlocked: the helper runs, the user is known, and the
    /// typed method's PAM service is installed. While it can't, the service is unavailable and
    /// never locks: a lock with nothing to unlock it would be permanent.
    fn usable(&self) -> Result<(), String> {
        let runnable = std::fs::metadata(&self.helper)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        if !runnable {
            return Err(format!(
                "the helper {} isn't there or isn't executable",
                self.helper.display()
            ));
        }
        helper::current_user()?;
        let methods = self.methods();
        let mut typed = methods.iter().filter(|spec| !spec.passive);
        let (Some(typed), None) = (typed.next(), typed.next()) else {
            return Err("a lock has exactly one method that isn't passive".to_owned());
        };
        // PAM falls back to its `other` stack, usually a refusal, for a service it doesn't know
        self.service_file(&typed.service).map(|_| ()).ok_or_else(|| {
            format!(
                "PAM has no service {}: {} hold none (install a PAM file of that name; on NixOS, \
                 set programs.atria.enable = true)",
                typed.service,
                self.service_dirs
                    .iter()
                    .map(|directory| directory.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }

    /// The directories whose changes can make the methods usable.
    fn watched_directories(&self) -> Vec<PathBuf> {
        self.service_dirs
            .iter()
            .cloned()
            .chain(self.helper.parent().map(PathBuf::from))
            .collect()
    }
}

/// What the UI thread reports.
#[derive(Clone, Copy)]
enum Report {
    /// The compositor's lock changed.
    State(CompositorLock),
    /// What the lock windows have of the keyboard and the screen.
    Screen(LockScreen),
    /// A key, pointer or touch event reached a lock window.
    Activity,
}

/// The wall-clock moment of the monotonic `at`, as of `now` and `wall`: the one kept for `at`,
/// unless the clocks moved apart by more than a second since (a suspend stops the monotonic
/// clock, a clock step moves the wall one), then the moment `wall` and `now` give.
fn kept_moment(kept: Option<(Instant, f64)>, at: Instant, now: Instant, wall: f64) -> f64 {
    let current = wall + at.saturating_duration_since(now).as_secs_f64();
    match kept {
        Some((was, end)) if was == at && (end - current).abs() <= 1.0 => end,
        _ => current,
    }
}

/// Has the UI thread report into `reports` from now on, the compositor's lock first.
fn watch_platform(ui: &Ui, reports: mpsc::UnboundedSender<Report>) {
    ui.tell(move |platform| {
        let flow = |sent: Result<(), mpsc::error::SendError<Report>>| {
            if sent.is_ok() {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        };
        let states = reports.clone();
        platform.watch_lock(Box::new(move |state| {
            flow(states.send(Report::State(state)))
        }));
        let screens = reports.clone();
        platform.watch_lock_screen(Box::new(move |screen| {
            flow(screens.send(Report::Screen(screen)))
        }));
        platform.watch_lock_activity(Box::new(move || flow(reports.send(Report::Activity))));
        platform.watchdog_while_locked();
    });
}

/// The lock service. A run waits for the UI thread to report the compositor's lock, locks again
/// if the marker says the shell ended while the session was locked, then follows the UI thread
/// (the compositor's lock, the lock windows' keyboard and screen, activity) and logind (`Lock`
/// on the user's session, and `PrepareForSleep` with a delay inhibitor), runs the authentication
/// methods' helpers and keeps the marker. Fails with:
///
/// - [`Error::NotUsable`], when nothing can authenticate the user:
///   [`Recovery::Unavailable`](atria_core::Recovery), until a watched directory changes so that
///   something can;
/// - [`Error::Platform`], when the UI thread reports nothing:
///   [`Recovery::Retry`](atria_core::Recovery).
///
/// A logind that can't be reached is logged and tried again after a growing wait, up to a minute;
/// the run goes on without it. A run that ends while the session is locked leaves the compositor
/// locked and the marker in place, so the next run locks again.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of a run, each read on its own"
)]
pub struct Lock {
    helper: PathBuf,
    system_bus: Option<String>,
    started: std::time::Instant,
    ui: Ui,
    machine: crate::machine::Machine,
    driver: Driver,
    marker: Option<Marker>,
    /// What the marker file is known to be, once written.
    marker_is: Option<bool>,
    reports: mpsc::UnboundedReceiver<Report>,
    logind: Option<Logind>,
    connecting: bool,
    logind_failures: u32,
    logind_retry: Option<Instant>,
    /// The wall-clock moment of the wait's end, fixed when it is first published so that a later
    /// state doesn't move it.
    retry_moment: Option<(Instant, f64)>,
    /// When the inhibitor goes although a lock window hasn't drawn yet.
    release_by: Option<Instant>,
    last_phase: LockPhase,
    /// The compositor was asked to lock for the `Locking` now.
    asked: bool,
    /// The compositor was asked to unlock for the `Unlocking` now.
    unlocking: bool,
    relocking: bool,
    milestones: Milestones,
    /// The lock request that waits for the compositor: its attempt ends when the session is
    /// locked, or when the compositor refuses.
    locking: Option<Attempt<LockFailureReason>>,
    /// The answer PAM checks: its attempt ends at PAM's verdict, or at its next question.
    answering: Option<Attempt<LockFailureReason>>,
}

impl std::fmt::Debug for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lock")
            .field("phase", &self.machine.state().phase)
            .finish_non_exhaustive()
    }
}

impl Service for Lock {
    const NAME: &'static str = "lock";
    type Config = LockConfig;
    type State = LockState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<LockView>()
            .failure::<LockFailureReason>()
            .action(Self::lock)
            .action(Self::answer);
    }

    async fn start(config: &LockConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        config.usable().map_err(|reason| {
            // a machine that resumes unlocked is a misconfigured one; the supervisor's own line is
            // a warning
            error!(
                reason,
                "this config imports Lock, but nothing can authenticate the user: the session is \
                 not locked on request or before sleep"
            );
            Error::NotUsable { reason }
        })?;
        let marker = config.backends.marker.clone().and_then(|path| {
            Marker::spawn(path)
                .inspect_err(|error| {
                    error!(
                        error = error_chain(error),
                        "no marker for the lock: a restarted shell can't lock the session again"
                    );
                })
                .ok()
        });
        let found = match &marker {
            Some(marker) => marker.exists().await,
            None => false,
        };
        let (reporter, reports) = mpsc::unbounded_channel();
        watch_platform(&config.ui, reporter);
        let driver = Driver::new(&config.methods(), config.timing, |spec| {
            config.runnable(spec)
        });
        let mut lock = Self {
            helper: config.helper.clone(),
            system_bus: config.backends.system_bus.clone(),
            started: config.backends.started,
            ui: config.ui.clone(),
            machine: crate::machine::Machine::default(),
            driver,
            marker,
            marker_is: found.then_some(true),
            reports,
            logind: None,
            connecting: false,
            logind_failures: 0,
            logind_retry: None,
            retry_moment: None,
            release_by: None,
            last_phase: LockPhase::Unlocked,
            asked: false,
            unlocking: false,
            relocking: false,
            milestones: Milestones::new(LockPhase::Unlocked),
            locking: None,
            answering: None,
        };
        // the compositor's lock first: it is locked whatever the marker says, and a lock that is
        // asked for while it is held is a lock that is held
        lock.first_report().await?;
        lock.milestones = Milestones::new(lock.machine.state().phase);
        if found {
            info!("the session was locked when the shell last ended: locking it again");
            lock.milestones.trigger(Trigger::Relock);
            lock.machine.owe();
        }
        lock.relocking = lock.machine.state().phase == LockPhase::Locking;
        // after the marker was read and the lock asked for: logind may take seconds to answer, and
        // the relock mustn't wait for it
        lock.settle(ctx).await;
        lock.connect_logind(ctx);
        Ok(lock)
    }

    /// The UI thread's reports always; logind's events while connected; the timers while set;
    /// the methods' helpers while a lock wants them; the windows while one reads the methods.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("platform", |lock| &mut lock.reports, Self::reported);
        if self.logind.is_some() {
            work.events("logind", |lock| &mut lock.logind, Self::logind_event);
        }
        work.at("logind-retry", self.logind_retry, Self::retry_logind);
        // passwords are taken again once this passes: the state says so
        work.at(
            "answer-delay",
            self.machine.retry_deadline(),
            Self::wait_over,
        );
        work.at("inhibitor", self.release_by, Self::release_inhibitor);
        work.at("methods", self.driver.wakeup(), Self::methods_due);
        if needs.reads(LockView::METHODS) {
            work.hold("windows", Self::windows_shown, Self::windows_gone);
        }
        for (index, serial, spec) in self.driver.runs() {
            work.process(
                "method",
                (index, serial),
                self.process(spec),
                Self::method_event,
            );
        }
        work
    }

    fn retry_when(config: &LockConfig, _cause: &Error) -> RetryWhen {
        let usable = config.clone();
        RetryWhen::usable(config.watched_directories(), move || usable.usable())
    }
}

impl Lock {
    async fn lock(&mut self, _: LockAction, ctx: &mut Ctx<Self>) -> Done<LockFailureReason> {
        self.milestones.trigger(Trigger::Request);
        let phase = self.machine.state().phase;
        let outcome = match phase {
            LockPhase::Unlocked | LockPhase::Locking => {
                self.machine.lock();
                self.locking = Some(ctx.attempt());
                Ok(())
            }
            LockPhase::Locked => Ok(()),
            LockPhase::Unlocking => Err(Failure::new(
                LockFailureReason::NotAllowed,
                "the session is being unlocked",
            )),
        };
        self.settle(ctx).await;
        outcome
    }

    async fn answer(
        &mut self,
        Answer { text }: Answer,
        ctx: &mut Ctx<Self>,
    ) -> Done<LockFailureReason> {
        let now = Instant::now();
        self.driver.natural_moment();
        let empty = text.is_empty();
        let taken = if text.expose().contains('\n') {
            // an answer is one line to the helper, and no answer has a newline
            if self.driver.typed_running() {
                self.driver.stop_typed(now);
                self.machine.end_attempt(MethodEnd::Refused, now);
                true
            } else if self.machine.begin_attempt(now, false) {
                self.machine.end_attempt(MethodEnd::Refused, now);
                true
            } else {
                false
            }
        } else if self.driver.typed_running() {
            if let Some((index, serial, answer)) = self.driver.answer_typed(text) {
                self.write(index, serial, &answer).await;
            } else {
                // the answer is dropped, and its attempt follows the check under way
                debug!("an answer while no question waits: dropped");
            }
            true
        } else if self.machine.begin_attempt(now, empty) {
            self.driver.begin_typed(text, now);
            true
        } else {
            debug!(
                "an answer while not locked, while one is checked, or before the wait after wrong \
                 ones is over: dropped"
            );
            false
        };
        if taken {
            self.answering = Some(ctx.attempt());
        }
        self.settle(ctx).await;
        if taken || empty {
            return Ok(());
        }
        Err(Failure::new(
            LockFailureReason::NotAllowed,
            "the lock takes no answer now",
        ))
    }

    fn process(&self, spec: &MethodSpec) -> Process {
        let mut arguments = vec![helper::METHOD.to_owned()];
        if spec.passive {
            arguments.push(helper::PASSIVE.to_owned());
        }
        arguments.push(spec.service.clone());
        let process = Process::program(&self.helper, arguments);
        if spec.passive {
            process
        } else {
            process.keep_stdin()
        }
    }

    /// Waits for the state the UI thread reports first.
    async fn first_report(&mut self) -> Result<(), Error> {
        loop {
            match timeout(PLATFORM_PATIENCE, self.reports.recv()).await {
                Ok(Some(Report::State(state))) => {
                    self.machine.compositor(state);
                    return Ok(());
                }
                Ok(Some(other)) => self.take(other),
                Ok(None) | Err(_) => return Err(Error::Platform),
            }
        }
    }

    fn take(&mut self, report: Report) {
        match report {
            Report::State(state) => self.machine.compositor(state),
            Report::Screen(screen) => self.machine.screen(screen),
            Report::Activity => self.driver.activity(),
        }
    }

    /// One line to the helper, which reads it at once.
    async fn write(&mut self, index: usize, serial: u64, answer: &Secret) {
        let line = answer_line(answer);
        let Some(stdin) = self.driver.stdin(index, serial) else {
            return;
        };
        match timeout(WRITE_PATIENCE, stdin.write_all(&line)).await {
            Ok(Ok(())) => {}
            // a helper that ended already says so by its end
            Ok(Err(error)) => debug!(error = error_chain(&error), "the helper took no answer"),
            Err(_elapsed) => warn!("the helper didn't read an answer in time"),
        }
    }

    /// When answers are taken again, as a moment on the wall clock; `None` while they are.
    fn retry_end(&mut self, now: Instant) -> Option<f64> {
        let Some(at) = self.machine.retry_at(now) else {
            self.retry_moment = None;
            return None;
        };
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let end = kept_moment(self.retry_moment, at, now, wall);
        self.retry_moment = Some((at, end));
        Some(end)
    }

    /// What follows every change: the methods, the marker, the state, and what the platform and
    /// logind are told for it.
    async fn settle(&mut self, ctx: &mut Ctx<Self>) {
        let now = Instant::now();
        let phase = self.machine.state().phase;
        let changed = phase != self.last_phase;
        if changed && phase != LockPhase::Unlocking {
            // a lock begins or ends: nothing of the one before is kept
            self.driver.reset();
        }
        let wanted = phase == LockPhase::Locked && !self.machine.asleep();
        self.driver.sync(wanted, now);

        // before anyone sees the state: a lock that isn't marked yet would not survive a crash
        let marked = self.machine.marked();
        if self.marker_is != Some(marked)
            && let Some(marker) = &self.marker
            && marker.set(marked).await
        {
            self.marker_is = Some(marked);
        }

        let mut state = self.machine.state().clone();
        state.retry_end = self.retry_end(now);
        state.awaiting = self.driver.awaiting();
        state.checking = state.checking && !state.awaiting;
        state.prompt = self.driver.prompt();
        state.notices = self.driver.notices();
        state.methods = self.driver.statuses();
        ctx.publish(state);

        if phase == LockPhase::Locking {
            if !std::mem::replace(&mut self.asked, true) {
                ctx.spawn(
                    self.ui.ask(|platform| platform.lock_session()),
                    Self::lock_answered,
                );
            }
        } else {
            self.asked = false;
        }
        if phase == LockPhase::Unlocking {
            if !std::mem::replace(&mut self.unlocking, true) {
                self.ui.tell(|platform| platform.unlock_session());
            }
        } else {
            self.unlocking = false;
        }

        self.milestones
            .observe(std::time::Instant::now(), phase, self.machine.presented());
        if self.relocking && phase == LockPhase::Locked {
            self.relocking = false;
            info!(
                elapsed_ms = self.started.elapsed().as_millis(),
                "session locked again"
            );
        }
        if changed && let Some(logind) = &self.logind {
            match phase {
                LockPhase::Locked => logind.set_locked_hint(true),
                LockPhase::Unlocked => logind.set_locked_hint(false),
                LockPhase::Locking | LockPhase::Unlocking => {}
            }
        }
        self.last_phase = phase;
        if self.machine.asleep() {
            self.let_logind_sleep(phase);
        }
        self.end_tries();
    }

    /// Ends the attempts whose try is over: a lock request once the session is locked or the
    /// compositor refused, an answer at PAM's verdict or its next question.
    fn end_tries(&mut self) {
        let state = self.machine.state();
        let (phase, failure) = (state.phase, state.failure);
        if phase != LockPhase::Locking
            && let Some(pending) = self.locking.take()
        {
            match failure {
                _ if matches!(phase, LockPhase::Locked | LockPhase::Unlocking) => pending.done(),
                Some(failure) => pending.fail(failure_of(failure, None)),
                None => pending.fail(Failure::new(LockFailureReason::Failed, "the lock ended")),
            }
        }
        let asks = self.driver.awaiting();
        if (asks || !state.checking)
            && let Some(pending) = self.answering.take()
        {
            match failure {
                _ if asks || phase == LockPhase::Unlocking => pending.done(),
                Some(failure) => {
                    let notices = self.driver.notices();
                    let said = notices.last().map(|notice| notice.text.as_str());
                    pending.fail(failure_of(failure, said));
                }
                None => pending.fail(Failure::new(
                    LockFailureReason::Failed,
                    "the check ended without a verdict",
                )),
            }
        }
    }

    /// Lets go of the sleep inhibitor when logind may go on: logind waits for the lock, and until
    /// a lock window has drawn, since the compositor says `locked` before its frame is on screen,
    /// and not for a lock that failed. A lock window that hasn't drawn holds it until
    /// `release_by`, which this sets once the session is locked.
    fn let_logind_sleep(&mut self, phase: LockPhase) {
        let presented = self.machine.presented();
        match phase {
            LockPhase::Unlocked => self.release_inhibitor_now(),
            LockPhase::Locked if presented => self.release_inhibitor_now(),
            LockPhase::Locked => {
                self.release_by
                    .get_or_insert_with(|| Instant::now() + LOCK_SCREEN_BOUND);
            }
            LockPhase::Locking | LockPhase::Unlocking => {}
        }
        if phase != LockPhase::Locked || presented {
            self.release_by = None;
        }
    }

    fn release_inhibitor_now(&mut self) {
        if let Some(logind) = &mut self.logind {
            logind.release();
        }
    }

    async fn reported(&mut self, report: Report, ctx: &mut Ctx<Self>) {
        self.take(report);
        self.settle(ctx).await;
    }

    async fn lock_answered(&mut self, answer: Option<Result<(), String>>, ctx: &mut Ctx<Self>) {
        // `None`: the UI thread is going away
        if let Some(Err(reason)) = answer {
            warn!(reason, "the compositor can't lock the session");
            self.machine.compositor(CompositorLock::Refused);
        }
        self.settle(ctx).await;
    }

    async fn wait_over(&mut self, ctx: &mut Ctx<Self>) {
        self.settle(ctx).await;
    }

    async fn release_inhibitor(&mut self, ctx: &mut Ctx<Self>) {
        self.release_by = None;
        self.release_inhibitor_now();
        self.settle(ctx).await;
    }

    async fn methods_due(&mut self, ctx: &mut Ctx<Self>) {
        self.driver.tick(&mut self.machine, Instant::now());
        self.settle(ctx).await;
    }

    /// A window reads the methods. A lock that a refusal left owed is asked for again, since a
    /// new config may be the one that can show it.
    async fn windows_shown(&mut self, ctx: &mut Ctx<Self>) {
        self.machine.relock();
        self.settle(ctx).await;
    }

    async fn windows_gone(&mut self, ctx: &mut Ctx<Self>) {
        self.settle(ctx).await;
    }

    async fn method_event(&mut self, key: &(usize, u64), event: ProcessEvent, ctx: &mut Ctx<Self>) {
        let &(index, serial) = key;
        match event {
            ProcessEvent::Started(stdin) => self.driver.started(index, serial, stdin),
            ProcessEvent::Line(line) => {
                if let Some(answer) = self.driver.line(index, serial, &line) {
                    self.write(index, serial, &answer).await;
                }
            }
            ProcessEvent::Ended(error) => {
                let code = match &error {
                    ProcessError::Exited { status, .. } => status.code(),
                    other => {
                        warn!(
                            error = error_chain(other),
                            "an authentication helper failed"
                        );
                        None
                    }
                };
                let id = self.driver.id(index).unwrap_or_default().to_owned();
                if self
                    .driver
                    .ended(index, serial, code, &mut self.machine, Instant::now())
                {
                    self.milestones.accepted_by(&id);
                }
            }
        }
        self.settle(ctx).await;
    }

    async fn logind_event(&mut self, event: Option<Event>, ctx: &mut Ctx<Self>) {
        match event {
            Some(Event::Lock) => {
                self.milestones.trigger(Trigger::Logind);
                let begins = self.machine.state().phase == LockPhase::Unlocked;
                self.machine.lock();
                if begins {
                    self.locking = ctx.begin_attempt::<LockView, _, _>(&LockAction);
                }
            }
            Some(Event::Sleeping) => {
                self.milestones.trigger(Trigger::Sleep);
                // a check under way is void: stopping it ends its helper, and an answer that was
                // on its way unlocks nothing
                if self.machine.sleeping() {
                    self.driver.stop_typed(Instant::now());
                }
            }
            Some(Event::Resumed) => {
                self.release_by = None;
                self.machine.resumed(Instant::now());
                self.driver.natural_moment();
                if let Some(logind) = &mut self.logind {
                    logind.inhibit().await;
                }
            }
            None => {
                warn!("logind went away: no locking on its request until it is back");
                self.logind = None;
                self.schedule_logind();
            }
        }
        self.settle(ctx).await;
    }

    /// Tries logind again after a wait that grows to a minute.
    fn schedule_logind(&mut self) {
        self.logind_failures = self.logind_failures.saturating_add(1);
        let doublings = self.logind_failures.saturating_sub(1).min(6);
        let wait = Duration::from_secs(1)
            .saturating_mul(1 << doublings)
            .min(LONGEST_LOGIND_WAIT);
        self.logind_retry = Some(Instant::now() + wait);
    }

    fn retry_logind(&mut self, ctx: &mut Ctx<Self>) {
        self.logind_retry = None;
        self.connect_logind(ctx);
    }

    fn connect_logind(&mut self, ctx: &mut Ctx<Self>) {
        let Some(address) = self.system_bus.clone() else {
            return;
        };
        if self.connecting || self.logind.is_some() {
            return;
        }
        self.connecting = true;
        ctx.spawn(
            async move { Logind::connect(&address).await },
            Self::logind_connected,
        );
    }

    async fn logind_connected(&mut self, result: Result<Logind, Source>, ctx: &mut Ctx<Self>) {
        self.connecting = false;
        match result {
            Ok(logind) => {
                self.logind_failures = 0;
                // a lock from before the connection
                if self.machine.state().phase == LockPhase::Locked {
                    logind.set_locked_hint(true);
                }
                self.logind = Some(logind);
            }
            Err(error) => {
                warn!(
                    error = error.as_ref() as &dyn std::error::Error,
                    "no logind: neither `loginctl lock-session` nor a suspend locks the session"
                );
                self.schedule_logind();
            }
        }
        self.settle(ctx).await;
    }
}

#[cfg(test)]
mod tests {
    use super::kept_moment;

    #[test]
    fn a_kept_moment_follows_the_clocks_when_they_move_apart() {
        let now = Instant::now();
        let at = now + Duration::from_secs(30);
        let first = kept_moment(None, at, now, 1_000.0);
        assert_eq!(first, 1_030.0);
        let later = now + Duration::from_secs(5);
        assert_eq!(
            kept_moment(Some((at, first)), at, later, 1_005.4),
            first,
            "the clocks agree: the moment stays"
        );
        // a suspend of 100 s: the wall clock moved on, the monotonic one didn't
        assert_eq!(kept_moment(Some((at, first)), at, later, 1_105.0), 1_130.0);
        assert_eq!(
            kept_moment(
                Some((at, first)),
                at + Duration::from_secs(1),
                later,
                1_005.0
            ),
            1_031.0,
            "another wait is another moment"
        );
    }
    use std::fs;

    use atria_core::definition::Service as _;
    use atria_test_support::FakePlatform;
    use tempfile::TempDir;

    use super::*;

    /// A config whose helper and PAM service exist, so that the service starts.
    fn config(dir: &TempDir, passive: bool) -> LockConfig {
        let helper = dir.path().join("atria-lock-auth");
        fs::write(&helper, "#!/bin/sh\nexec sleep 600\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.path().join("password"), "").unwrap();
        fs::write(dir.path().join("fingerprint"), "").unwrap();
        let mut methods = vec![MethodSpec::password()];
        methods[0].service = "password".to_owned();
        if passive {
            methods.push(MethodSpec {
                id: "fingerprint".to_owned(),
                label: "Fingerprint".to_owned(),
                passive: true,
                service: "fingerprint".to_owned(),
            });
        }
        LockConfig::new(
            Backends {
                system_bus: None,
                marker: None,
                started: std::time::Instant::now(),
            },
            helper,
            methods,
            FakePlatform::new().ui(),
        )
        .with_service_dirs(vec![dir.path().to_owned()])
    }

    fn reading() -> Needs<Lock> {
        Needs::default().read(LockView::METHODS)
    }

    #[test]
    fn a_passive_stack_with_pam_faillock_is_unusable_directly_or_through_an_include() {
        let dir = TempDir::new().unwrap();
        let config = config(&dir, true);
        let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
        let passive = |service: &str| MethodSpec {
            id: "fingerprint".to_owned(),
            label: "Fingerprint".to_owned(),
            passive: true,
            service: service.to_owned(),
        };
        write(
            "clean",
            "auth sufficient pam_fprintd.so\nauth include base # pam_faillock\\n",
        );
        write("base", "auth required pam_unix.so\n");
        write("direct", "auth required pam_faillock.so preauth\n");
        write(
            "through",
            "auth sufficient pam_fprintd.so\n@include middle\n",
        );
        write("middle", "auth substack direct\n");
        assert_eq!(config.runnable(&passive("clean")), Ok(()));
        assert!(
            config
                .runnable(&passive("direct"))
                .unwrap_err()
                .contains("pam_faillock")
        );
        assert!(
            config
                .runnable(&passive("through"))
                .unwrap_err()
                .contains("pam_faillock")
        );
        // the typed method's own failures are meant to count
        let typed = MethodSpec {
            passive: false,
            ..passive("direct")
        };
        assert_eq!(config.runnable(&typed), Ok(()));
    }

    /// The wait ends once a PAM file appears in a service directory, or the helper becomes
    /// executable: each is a directory of its own here.
    #[tokio::test]
    async fn the_retry_waits_for_the_pam_file_and_the_helper() {
        let dir = TempDir::new().unwrap();
        let pam = dir.path().join("pam.d");
        fs::create_dir(&pam).unwrap();
        let config = config(&dir, false).with_service_dirs(vec![pam.clone()]);
        let cause = Error::NotUsable {
            reason: String::new(),
        };
        let waiting = || {
            <Lock as Service>::retry_when(&config, &cause)
                .into_wait()
                .unwrap()
        };
        let patience = Duration::from_secs(5);
        let unresolved = Duration::from_millis(300);

        let mut wait = waiting();
        assert!(timeout(unresolved, &mut wait).await.is_err());
        fs::write(pam.join("password"), "").unwrap();
        timeout(patience, wait).await.unwrap().unwrap();

        let helper = dir.path().join("atria-lock-auth");
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o644)).unwrap();
        let mut wait = waiting();
        assert!(timeout(unresolved, &mut wait).await.is_err());
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        timeout(patience, wait).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs_and_state() {
        let dir = TempDir::new().unwrap();
        let config = config(&dir, false);
        let mut ctx = Ctx::detached();
        let mut lock = Lock::start(&config, &mut ctx).await.unwrap();

        // at rest the platform is all that is followed: no helper, no timer, no window
        assert_eq!(lock.work(&Needs::default()).described(), ["platform"]);
        assert_eq!(
            lock.work(&reading()).described(),
            ["platform", "windows[()](held, ())"],
            "a window that reads the methods"
        );

        // a typed answer starts the typed method and arms its deadline
        lock.machine.compositor(CompositorLock::Locked);
        lock.settle(&mut ctx).await;
        lock.answer(
            Answer {
                text: Secret::from("right"),
            },
            &mut ctx,
        )
        .await
        .unwrap();
        let work = lock.work(&Needs::default()).described();
        assert_eq!(work.len(), 3, "{work:?}");
        assert_eq!(work[0], "platform");
        assert_eq!(work[1], "methods(at)");
        assert_eq!(work[2], "method[(0, 1)](process)");
    }

    #[tokio::test]
    async fn a_locked_session_runs_the_passive_method_and_the_wait_after_wrong_answers_is_a_timer()
    {
        let dir = TempDir::new().unwrap();
        let config = config(&dir, true);
        let mut ctx = Ctx::detached();
        let mut lock = Lock::start(&config, &mut ctx).await.unwrap();
        lock.machine.compositor(CompositorLock::Locked);
        lock.settle(&mut ctx).await;
        // no window reads the methods, and the passive one runs
        let work = lock.work(&Needs::default()).described();
        assert!(
            work.iter().any(|item| item.starts_with("method[(1, 1)]")),
            "{work:?}"
        );
        lock.windows_gone(&mut ctx).await;
        let work = lock.work(&Needs::default()).described();
        assert!(
            work.iter().any(|item| item.starts_with("method[(1, 1)]")),
            "{work:?}"
        );

        for _ in 0..5 {
            assert!(lock.machine.begin_attempt(Instant::now(), false));
            lock.machine.end_attempt(MethodEnd::Refused, Instant::now());
        }
        let work = lock.work(&Needs::default()).described();
        assert!(work.contains(&"answer-delay(at)".to_owned()), "{work:?}");
    }

    #[test]
    fn the_service_is_named_for_msg_stats_and_has_one_global() {
        let definition = Lock::definition();
        assert_eq!(definition.service, "lock");
        assert_eq!(definition.globals.len(), 1);
        assert_eq!(
            definition.globals[0].needed,
            atria_core::definition::Needed::WithKind("LockWindow")
        );
    }
}
