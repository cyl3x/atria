//! The [`Polkit`] service: serves the agent object on the system bus, registers it with polkitd
//! while a `Logic` window places [`PolkitAgent`], and drives polkit's helper for each request.
//!
//! **What holds the actor up:** registering with polkitd and unregistering are bus calls bounded
//! by the bus's 5 s method timeout; reaching the helper is bounded by 5 s as well, and an answer
//! is a line written to its pipe or socket, which it reads at once. Waiting for a dialog to be
//! seen is a task of its own.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::actor::{Attempt, Ctx, Done, Failure, Needs, RetryWhen, Service, Surface, Work};
use atria_core::ui::{LockState, Presented, Ui};
use atria_dbus::{Bus, Name, Owners, every_bus_name};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{Instant, sleep};
use tracing::{debug, info, warn};

use crate::Error;
use crate::authority;
use crate::helper::{Cookie, Helper, Line, Writer};
use crate::identity;
use crate::machine::{Effect, Heard, Machine, Outcome, Refusal};
use crate::server::{Call, PATH, Server};
use crate::state::{Phase, PolkitState, UserName};
use crate::view::{
    Answer, Cancel, PolkitAgent, PolkitFailureReason, PolkitView, SelectIdentity, request_number,
};

/// The global whose windows a request's dialog is in.
const GLOBAL: &str = "Polkit";
/// How long a request waits for a window that shows it before it's cancelled.
const GRACE: Duration = Duration::from_secs(5);
/// How long after a window that shows the global was missing or went the wait for one is asked
/// again: a window shows a moment after its request is published.
const RETRY: Duration = Duration::from_millis(100);
/// How often a service that can't start because another agent is registered is tried again. There
/// is no event for it that's worth a watch.
const RECHECK: Duration = Duration::from_secs(30);
/// The locale polkit translates its messages to, where the environment names none.
const DEFAULT_LOCALE: &str = "en_US.UTF-8";

/// Where the service finds what it reads and talks to. Explicit, so that a test can't reach the
/// real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the system bus, where polkitd is.
    pub system_bus: String,
    /// The logind session to register the agent for; `None` asks logind for this process's.
    pub session: Option<String>,
    /// How polkit's helper is reached.
    pub helper: Helper,
}

impl Backends {
    /// The machine's own: the system bus at `$DBUS_SYSTEM_BUS_ADDRESS` or the standard address,
    /// this process's session, and polkit's helper ([`Helper::system`]).
    pub fn system() -> Self {
        Self {
            system_bus: atria_dbus::system_bus_address(),
            session: None,
            helper: Helper::system(),
        }
    }
}

/// What the service keeps across its runs.
#[derive(Debug)]
struct Kept {
    /// The number of the last request, so that ids don't repeat: an action typed for a request of
    /// an earlier run names none of this one's.
    last_id: AtomicU64,
    /// Whether the session is locking or locked; locked until the lock's first report.
    locked: AtomicBool,
}

/// What the service keeps across its runs: its backends, and the capability that reaches the UI
/// thread, where the session lock is reported and the dialog's presentation seen. A clone shares
/// what is kept.
#[derive(Debug, Clone)]
pub struct PolkitConfig {
    backends: Backends,
    ui: Ui,
    kept: Arc<Kept>,
}

impl PolkitConfig {
    /// The config for `backends`, which a test gives a fake polkitd and a fake helper. Whoever
    /// calls this decides which program the user's password goes to: it's code in the binary,
    /// never read from the config or the environment.
    #[must_use]
    pub fn new(backends: Backends, ui: Ui) -> Self {
        Self {
            backends,
            ui,
            kept: Arc::new(Kept {
                last_id: AtomicU64::new(0),
                locked: AtomicBool::new(true),
            }),
        }
    }

    /// The machine's own backends ([`Backends::system`]).
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        Self::new(Backends::system(), ui)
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

/// Whether the session is locking or locked: a refused lock holds nothing.
fn is_locked(state: LockState) -> bool {
    matches!(state, LockState::Locking | LockState::Locked)
}

/// A helper session: where answers go, and the task reading its lines.
struct HelperSession {
    generation: u64,
    writer: Writer,
    reader: JoinHandle<()>,
}

/// What became of the wait for a request's dialog to be seen.
#[derive(Debug, PartialEq, Eq)]
enum Waited {
    /// A window that shows the global presented a frame on an output.
    Presented,
    /// No window showed the global for [`GRACE`].
    Nobody,
}

/// The polkit service.
///
/// It connects to the system bus, serves `org.freedesktop.PolicyKit1.AuthenticationAgent`, and
/// while [`PolkitAgent`] is placed registers the object with polkitd for this process's session.
/// Then it answers polkitd's requests one at a time by driving polkit's own helper, which asks
/// PAM; the service never sees a password's verdict except as the helper's `SUCCESS`, and never
/// checks one. A request that no window shows for five seconds is cancelled.
///
/// Fails with:
///
/// - [`Error::NoHelper`], when no helper can be reached:
///   [`Recovery::Unavailable`](atria_core::Recovery), until one appears;
/// - [`Error::AgentExists`], when the session has an agent already: the same, with the reason
///   `in use`, checked again every 30 s;
/// - [`Error::Session`] and [`Error::Register`], when logind or polkitd isn't on the bus:
///   [`Recovery::Unavailable`](atria_core::Recovery) until both names have an owner, otherwise
///   [`Recovery::Retry`](atria_core::Recovery), as every other error is.
///
/// A polkitd that restarts ends every request and is registered with again.
pub struct Polkit {
    backends: Backends,
    ui: Ui,
    kept: Arc<Kept>,
    bus: Bus,
    owners: Owners,
    /// The bus name of polkitd's connection: the only caller let in. While unknown, no one is.
    polkitd: Arc<Mutex<Option<String>>>,
    calls: mpsc::Receiver<Call>,
    lock: mpsc::UnboundedReceiver<LockState>,
    locale: String,
    machine: Machine,
    /// Where each request's `BeginAuthentication` call waits for its answer.
    replies: HashMap<Cookie, oneshot::Sender<Outcome>>,
    helper: Option<HelperSession>,
    heard_sender: mpsc::Sender<(u64, Heard)>,
    heard: mpsc::Receiver<(u64, Heard)>,
    /// The waits for a dialog to be seen, at most one.
    presentations: JoinSet<(u64, Waited)>,
    /// The request `presentations` waits for.
    waiting: Option<u64>,
    /// The session the agent is registered for, while it is.
    registered: Option<String>,
    /// The answer the helper checks.
    answering: Option<Answering>,
}

/// An answer the helper checks, and what shows how it ended.
struct Answering {
    /// The request it answers.
    id: u64,
    /// Its cookie, which names the request's end.
    cookie: Cookie,
    /// How many answers had been refused when it was sent: more says this one was.
    failures: u32,
    pending: Attempt<PolkitFailureReason>,
}

impl fmt::Debug for Polkit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Polkit")
            .field("registered", &self.registered)
            .finish_non_exhaustive()
    }
}

impl Service for Polkit {
    const NAME: &'static str = "polkit";
    type Config = PolkitConfig;
    type State = PolkitState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<PolkitView>()
            .failure::<PolkitFailureReason>()
            .action(Self::answer)
            .action(Self::select_identity)
            .action(Self::cancel)
            .activity::<PolkitAgent>();
    }

    async fn start(config: &PolkitConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        config
            .backends
            .helper
            .usable()
            .map_err(|reason| Error::NoHelper { reason })?;
        let preferred = identity::user_of(nix::unistd::getuid().as_raw()).await;
        let bus = Bus::connect(&config.backends.system_bus)
            .await
            .map_err(Error::Bus)?;
        let polkitd = Arc::new(Mutex::new(None));
        let (server, calls) = Server::new(Arc::clone(&polkitd));
        bus.connection()
            .object_server()
            .at(PATH, server)
            .await
            .map_err(|source| Error::Bus(atria_dbus::Error::Subscribe(Box::new(source))))?;
        let owners = Owners::follow(&bus, &[Name::Exact(authority::POLKIT)])
            .await
            .map_err(Error::Bus)?;
        set_owner(
            &polkitd,
            owners.owner(authority::POLKIT).map(ToString::to_string),
        );
        let (heard_sender, heard) = mpsc::channel(crate::server::QUEUE);
        let polkit = Self {
            backends: config.backends.clone(),
            ui: config.ui.clone(),
            kept: Arc::clone(&config.kept),
            bus,
            owners,
            polkitd,
            calls,
            // the watch reports the lock at once; until then the session counts as locked
            lock: config.follow_lock(),
            locale: locale(),
            machine: Machine::new(preferred, config.kept.locked.load(Ordering::Relaxed))
                .numbered_after(config.kept.last_id.load(Ordering::Relaxed)),
            replies: HashMap::new(),
            helper: None,
            heard_sender,
            heard,
            presentations: JoinSet::new(),
            waiting: None,
            registered: None,
            answering: None,
        };
        ctx.publish(polkit.machine.state());
        Ok(polkit)
    }

    /// The calls from polkitd, its name's owner and the lock, always; the helper's lines while one
    /// runs; the wait for a dialog while one is awaited; and the registration while a counting
    /// `Logic` window places [`PolkitAgent`].
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("calls", |polkit| &mut polkit.calls, Self::call)
            .events("owners", |polkit| &mut polkit.owners, Self::owner_moved)
            .events("lock", |polkit| &mut polkit.lock, Self::lock_changed);
        if self.helper.is_some() {
            work.events("helper", |polkit| &mut polkit.heard, Self::helper_said);
        }
        if !self.presentations.is_empty() {
            work.events(
                "presentation",
                |polkit| &mut polkit.presentations,
                Self::presentation,
            );
        }
        if needs.placed::<PolkitAgent>().is_some() {
            work.hold("agent", Self::register, Self::unregister);
        }
        work
    }

    /// What was missing when a run ended: the helper's files, polkitd's and logind's names, or
    /// time, for another agent that leaves no event.
    fn retry_when(config: &PolkitConfig, cause: &Error) -> RetryWhen {
        match cause {
            Error::NoHelper { .. } => {
                let helper = config.backends.helper.clone();
                RetryWhen::usable(helper.watched_directories(), move || helper.usable())
            }
            Error::AgentExists => RetryWhen::after(RECHECK),
            _ => every_bus_name(
                &config.backends.system_bus,
                &[
                    Name::Exact(authority::POLKIT),
                    Name::Exact(authority::LOGIND),
                ],
            ),
        }
    }
}

impl Polkit {
    async fn answer(&mut self, answer: Answer, ctx: &mut Ctx<Self>) -> Done<PolkitFailureReason> {
        let Answer { request_id, text } = answer;
        let id = request_number(&request_id);
        if let Some(refusal) = self.machine.refusal(id, &text) {
            return Err(refused(refusal));
        }
        let state = self.machine.state();
        if let (Some(cookie), Some(request)) = (self.machine.front_cookie(), state.request) {
            self.answering = Some(Answering {
                id,
                cookie,
                failures: request.failures,
                pending: ctx.attempt(),
            });
        }
        let effects = self.machine.answer(id, text);
        self.apply(effects).await;
        self.settle(ctx);
        Ok(())
    }

    async fn select_identity(&mut self, select: SelectIdentity, ctx: &mut Ctx<Self>) {
        let SelectIdentity {
            request_id,
            identity_id,
        } = select;
        let effects = self
            .machine
            .select(request_number(&request_id), &UserName(identity_id));
        self.apply(effects).await;
        self.settle(ctx);
    }

    async fn cancel(&mut self, cancel: Cancel, ctx: &mut Ctx<Self>) {
        let effects = self
            .machine
            .cancel_active(request_number(&cancel.request_id));
        self.apply(effects).await;
        self.settle(ctx);
    }

    /// Registers the agent with polkitd for this process's session. The owner of polkitd's name
    /// is looked up first, starting polkitd where the bus can activate it, and is the one calls
    /// are taken from before polkitd's first can arrive.
    async fn register(&mut self, _ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let connection = self.bus.connection().clone();
        let session = match &self.backends.session {
            Some(session) => session.clone(),
            None => authority::session_id(&connection)
                .await
                .map_err(|source| Error::Session {
                    source: Box::new(source),
                })?,
        };
        set_owner(&self.polkitd, Some(authority::owner(&connection).await?));
        authority::register(&connection, &session, &self.locale).await?;
        info!(session, "registered as the session's authentication agent");
        self.registered = Some(session);
        Ok(())
    }

    /// Ends the requests, so no call waits for an agent that's gone, and takes the agent back
    /// from polkitd. Failures only matter to the log.
    async fn unregister(&mut self, ctx: &mut Ctx<Self>) {
        let effects = self.machine.cancel_all();
        self.apply(effects).await;
        self.settle(ctx);
        let Some(session) = self.registered.take() else {
            return;
        };
        if let Err(error) = authority::unregister(self.bus.connection(), &session).await {
            debug!(
                error = &error as &dyn std::error::Error,
                "unregistering the agent"
            );
        }
    }

    /// A call from polkitd. One that comes while no window places the agent is cancelled: the
    /// registration is on its way out.
    async fn call(&mut self, call: Call, ctx: &mut Ctx<Self>) {
        let effects = match call {
            Call::Begin { entry, outcome } => {
                if ctx.needs().placed::<PolkitAgent>().is_none() {
                    // the caller may have hung up
                    drop(outcome.send(Outcome::Cancelled));
                    return;
                }
                debug!(action = entry.action_id, "polkit asks for authentication");
                self.replies.insert(entry.cookie.clone(), outcome);
                self.machine.begin(*entry)
            }
            Call::Cancel(cookie) => self.machine.cancel(&cookie),
        };
        self.apply(effects).await;
        self.settle(ctx);
    }

    /// polkitd's name changed hands. A restart ends what polkitd asked, and the new one doesn't
    /// know the agent: it is registered again. The name's first owner is a change too when
    /// polkitd started for the registration's own call, which knows it already.
    async fn owner_moved(
        &mut self,
        moved: Result<BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        moved.map_err(Error::Bus)?;
        let owner = self
            .owners
            .owner(authority::POLKIT)
            .map(ToString::to_string);
        if replace_owner(&self.polkitd, owner.as_deref()) {
            let effects = self.machine.cancel_all();
            self.apply(effects).await;
            self.settle(ctx);
            if owner.is_some()
                && let Some(session) = self.registered.clone()
            {
                authority::register(self.bus.connection(), &session, &self.locale).await?;
                info!("polkitd restarted: registered again");
            }
        }
        Ok(())
    }

    /// The session starts locking or is unlocked. A lock stops the helper, whose request starts
    /// over after the unlock.
    async fn lock_changed(&mut self, state: LockState, ctx: &mut Ctx<Self>) {
        let locked = is_locked(state);
        let effects = self.machine.locked(locked);
        self.apply(effects).await;
        self.settle(ctx);
    }

    /// What the helper of a generation said.
    async fn helper_said(&mut self, (generation, heard): (u64, Heard), ctx: &mut Ctx<Self>) {
        let effects = self.machine.heard(generation, heard);
        self.apply(effects).await;
        self.settle(ctx);
    }

    /// A request's dialog was seen, or nobody shows it. A wait that was aborted says nothing.
    async fn presentation(&mut self, done: Result<(u64, Waited), JoinError>, ctx: &mut Ctx<Self>) {
        let Ok((request, waited)) = done else {
            return;
        };
        let effects = match waited {
            Waited::Presented => self.machine.presented(request),
            Waited::Nobody if self.machine.awaiting_presentation() == Some(request) => {
                warn!("no window shows the request: cancelling the requests");
                self.machine.cancel_all()
            }
            Waited::Nobody => Vec::new(),
        };
        self.apply(effects).await;
        self.settle(ctx);
    }

    /// Publishes where the requests stand, and keeps one wait for the dialog of the request that
    /// needs it.
    fn settle(&mut self, ctx: &mut Ctx<Self>) {
        self.kept
            .last_id
            .store(self.machine.last_id(), Ordering::Relaxed);
        let state = self.machine.state();
        self.follow_answer(&state);
        ctx.publish(state);
        let awaiting = self.machine.awaiting_presentation();
        if awaiting != self.waiting {
            self.presentations.abort_all();
            self.waiting = awaiting;
            if let Some(request) = awaiting {
                self.presentations
                    .spawn(wait_presented(self.ui.clone(), request));
            }
        }
    }

    /// Ends the answer's attempt once the helper gave a verdict: a refusal counted, the helper's
    /// end, or the request gone without one (a lock, another identity).
    fn follow_answer(&mut self, state: &PolkitState) {
        let Some(answering) = &self.answering else {
            return;
        };
        let request = state
            .request
            .as_ref()
            .filter(|request| request.id == answering.id);
        let failure = match request {
            Some(request) if request.phase == Phase::Checking => return,
            Some(request) if request.failures > answering.failures => {
                Failure::new(PolkitFailureReason::WrongSecret, "the answer was refused")
            }
            Some(request) if request.phase == Phase::Failed => {
                Failure::new(PolkitFailureReason::Ended, request.error.clone())
            }
            _ => Failure::new(PolkitFailureReason::Failed, "the request moved on"),
        };
        if let Some(answering) = self.answering.take() {
            answering.pending.fail(failure);
        }
    }

    /// Carries out the effects in order, and what failing to carry one out leads to.
    async fn apply(&mut self, effects: Vec<Effect>) {
        let mut work: VecDeque<Effect> = effects.into();
        while let Some(effect) = work.pop_front() {
            match effect {
                Effect::Stop => self.stop(),
                Effect::Done { cookie, outcome } => {
                    if let Some(answering) = self.answering.take_if(|it| it.cookie == cookie) {
                        match &outcome {
                            Outcome::Authenticated => answering.pending.done(),
                            Outcome::Cancelled => answering.pending.fail(Failure::new(
                                PolkitFailureReason::NotFound,
                                "the request ended",
                            )),
                            Outcome::Failed(reason) => answering
                                .pending
                                .fail(Failure::new(PolkitFailureReason::Failed, reason)),
                        }
                    }
                    if let Some(reply) = self.replies.remove(&cookie) {
                        // the call hung up (polkitd went away): no one is left to tell
                        drop(reply.send(outcome));
                    }
                }
                Effect::Send(secret) => {
                    let sent = match &mut self.helper {
                        Some(session) => session
                            .writer
                            .secret(&secret)
                            .await
                            .map_err(|reason| (session.generation, reason)),
                        None => Ok(()),
                    };
                    if let Err((generation, reason)) = sent {
                        work.extend(self.machine.heard(generation, Heard::Ended(reason)));
                    }
                }
                Effect::Start {
                    generation,
                    user,
                    cookie,
                } => {
                    debug!(%user, generation, "starting polkit's helper");
                    if let Err(reason) = self.start_helper(generation, &user, &cookie).await {
                        work.extend(self.machine.heard(generation, Heard::Ended(reason)));
                    }
                }
            }
        }
    }

    async fn start_helper(
        &mut self,
        generation: u64,
        user: &UserName,
        cookie: &Cookie,
    ) -> Result<(), String> {
        let mut launched = self.backends.helper.launch(user, cookie).await?;
        let heard = self.heard_sender.clone();
        let reader = tokio::spawn(async move {
            loop {
                let line = launched.lines.next().await;
                let last = matches!(line, Ok(Line::Success | Line::Failure) | Err(_));
                let line = line.map_or_else(Heard::Ended, Heard::Line);
                if heard.send((generation, line)).await.is_err() || last {
                    return;
                }
            }
        });
        self.helper = Some(HelperSession {
            generation,
            writer: launched.writer,
            reader,
        });
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(session) = self.helper.take() {
            session.reader.abort();
        }
    }
}

/// Why an answer isn't taken, in the words of the failure reasons.
fn refused(refusal: Refusal) -> Failure<PolkitFailureReason> {
    match refusal {
        Refusal::NoRequest => Failure::new(
            PolkitFailureReason::NotFound,
            "that request isn't the one being answered",
        ),
        Refusal::NoQuestion => Failure::new(
            PolkitFailureReason::NotAllowed,
            "the request waits for no answer",
        ),
        Refusal::BadAnswer => Failure::new(
            PolkitFailureReason::Invalid,
            "an answer is one line of at most 510 bytes",
        ),
    }
}

/// Resolves once a window that shows the global presented a frame on an output, or after
/// [`GRACE`] with no such window shown. There is no timer for a window that is shown but out of
/// sight, such as one on an output that is off: the wait lasts until an output shows it. A window
/// that isn't shown yet, or went, is asked about again after [`RETRY`].
async fn wait_presented(ui: Ui, request: u64) -> (u64, Waited) {
    let mut nobody_since: Option<Instant> = None;
    loop {
        let (done, answer) = oneshot::channel();
        ui.tell(move |platform| {
            platform.after_presented(
                GLOBAL,
                Box::new(move |presented| {
                    // the wait may have ended meanwhile
                    let _ended = done.send(presented);
                }),
            );
        });
        match answer.await {
            Ok(Presented::Presented) => return (request, Waited::Presented),
            Ok(Presented::Discarded) => nobody_since = None,
            // an answer that never comes is the UI thread's end: nobody shows anything
            Ok(Presented::NotShown) | Err(_) => {
                let since = *nobody_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= GRACE {
                    return (request, Waited::Nobody);
                }
            }
        }
        sleep(RETRY).await;
    }
}

/// The locale polkit translates its messages to.
fn locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| DEFAULT_LOCALE.to_owned())
}

/// Makes `owner` the one calls are taken from.
fn set_owner(polkitd: &Mutex<Option<String>>, owner: Option<String>) {
    *polkitd.lock().unwrap_or_else(PoisonError::into_inner) = owner;
}

/// Makes `owner` the one calls are taken from; whether it differs from the one before.
fn replace_owner(polkitd: &Mutex<Option<String>>, owner: Option<&str>) -> bool {
    let mut known = polkitd.lock().unwrap_or_else(PoisonError::into_inner);
    let changed = known.as_deref() != owner;
    *known = owner.map(str::to_owned);
    changed
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::future::poll_fn;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use atria_core::actor::Needs;
    use atria_core::ui::{LockScreen, Platform};
    use atria_headless_fakes::polkitd::Polkitd;
    use atria_test_support::PrivateBus;
    use tempfile::TempDir;
    use tokio::time::timeout;

    use super::*;
    use crate::helper::Helper;
    use crate::machine::Entry;
    use crate::state::{Identity, Phase, Secret};

    type Done = Box<dyn FnOnce(Presented) + Send>;

    /// A platform whose `after_presented` answers from a script: `Some` answers, `None` holds the
    /// wait, as a window out of sight does.
    #[derive(Default)]
    struct Script {
        answers: Mutex<VecDeque<Option<Presented>>>,
        held: Mutex<Vec<Done>>,
    }

    impl Script {
        fn ui(answers: impl IntoIterator<Item = Option<Presented>>) -> Ui {
            let script = Arc::new(Self {
                answers: Mutex::new(answers.into_iter().collect()),
                held: Mutex::default(),
            });
            Ui::new(move |job| job(&*script))
        }
    }

    impl Platform for Script {
        fn lock_supported(&self) -> bool {
            false
        }
        fn lock_session(&self) -> Result<(), String> {
            Err("a fake".into())
        }
        fn unlock_session(&self) {}
        fn watch_lock(&self, mut report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>) {
            // kept for the run: the reports the test doesn't send are none
            let _flow = report(LockState::Unlocked);
        }
        fn watch_lock_screen(&self, _report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {
        }
        fn watch_lock_activity(&self, _report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {}
        fn watchdog_while_locked(&self) {}
        fn set_lock_window_kind(&self, _present: bool) {}
        fn request(&self, _line: &str) -> Result<(), String> {
            Ok(())
        }
        fn after_presented(&self, global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
            assert_eq!(global, "Polkit");
            let answer = self
                .answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or(Some(Presented::Presented));
            match answer {
                Some(answer) => done(answer),
                None => self
                    .held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(done),
            }
        }
        fn quit(&self) {}
        fn runtime_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    #[test]
    fn an_owner_is_a_change_only_when_it_differs_from_the_known_one() {
        let known = Mutex::new(Some(":1.5".to_owned()));
        assert!(!replace_owner(&known, Some(":1.5")), "announced again");
        assert!(replace_owner(&known, None), "polkitd left");
        assert!(replace_owner(&known, Some(":1.9")), "and came back");
        assert!(!replace_owner(&known, Some(":1.9")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_dialog_that_was_presented_ends_the_wait_at_once() {
        let ui = Script::ui([Some(Presented::Presented)]);
        assert_eq!(wait_presented(ui, 4).await, (4, Waited::Presented));
    }

    #[tokio::test(start_paused = true)]
    async fn a_dialog_that_isnt_shown_is_waited_for_until_the_grace_runs_out() {
        let ui = Script::ui(std::iter::repeat_n(Some(Presented::NotShown), 1000));
        let started = Instant::now();
        assert_eq!(wait_presented(ui, 1).await, (1, Waited::Nobody));
        let waited = started.elapsed();
        assert!(waited >= GRACE && waited < GRACE + 2 * RETRY, "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_that_appears_within_the_grace_is_waited_for() {
        let ui = Script::ui([
            Some(Presented::NotShown),
            Some(Presented::Discarded),
            Some(Presented::Presented),
        ]);
        assert_eq!(wait_presented(ui, 1).await, (1, Waited::Presented));
    }

    #[tokio::test(start_paused = true)]
    async fn a_discarded_frame_starts_the_grace_over() {
        let mut answers = vec![Some(Presented::NotShown); 40];
        answers.push(Some(Presented::Discarded));
        answers.extend(std::iter::repeat_n(Some(Presented::NotShown), 40));
        answers.push(Some(Presented::Presented));
        let ui = Script::ui(answers);
        // 80 asks at 100 ms are beyond the grace, but never 5 s in a row
        assert_eq!(wait_presented(ui, 1).await, (1, Waited::Presented));
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_out_of_sight_is_waited_for_without_a_limit() {
        let ui = Script::ui([None]);
        let wait = timeout(Duration::from_hours(24), wait_presented(ui, 1)).await;
        assert!(wait.is_err(), "the wait ended with {wait:?}");
    }

    /// A helper that asks for a password.
    fn helper(dir: &TempDir) -> Helper {
        let script = dir.path().join("polkit-agent-helper-1");
        std::fs::write(
            &script,
            "#!/bin/sh\nread cookie\necho 'PAM_PROMPT_ECHO_OFF Password: '\nread answer\necho SUCCESS\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        Helper::Program(script)
    }

    fn entry(cookie: &str) -> Box<Entry> {
        Box::new(Entry {
            id: 0,
            cookie: Cookie(cookie.to_owned()),
            action_id: "org.example.act".into(),
            message: "Authentication is needed".into(),
            icon: String::new(),
            details: Vec::new(),
            identities: vec![Identity {
                name: UserName("alice".into()),
                label: "alice".into(),
            }],
        })
    }

    fn placed() -> Needs<Polkit> {
        Needs::default().place(PolkitAgent)
    }

    async fn started(bus: &PrivateBus, dir: &TempDir, ui: Ui) -> (Polkit, Ctx<Polkit>) {
        let config = PolkitConfig::new(
            Backends {
                system_bus: bus.address.clone(),
                session: Some("c7".into()),
                helper: helper(dir),
            },
            ui,
        );
        let mut ctx = Ctx::detached();
        let polkit = Polkit::start(&config, &mut ctx).await.unwrap();
        (polkit, ctx)
    }

    #[tokio::test]
    async fn work_follows_polkitd_and_the_lock_and_the_rest_only_while_it_has_work() {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        let dir = TempDir::new().unwrap();
        let (mut polkit, mut ctx) = started(&bus, &dir, Script::ui([None])).await;
        assert_eq!(
            polkit.work(&Needs::default()).described(),
            ["calls", "owners", "lock"],
            "nothing placed: nothing registered"
        );
        assert_eq!(
            polkit.work(&placed()).described(),
            ["calls", "owners", "lock", "agent[()](held, ())"]
        );

        // a request waits for its dialog to be seen, and has no helper until then
        ctx.set_needs(&placed());
        let (outcome, _answer) = oneshot::channel();
        polkit
            .call(
                Call::Begin {
                    entry: entry("cookie-1"),
                    outcome,
                },
                &mut ctx,
            )
            .await;
        assert_eq!(
            ctx.published()
                .request
                .as_ref()
                .map(|request| &request.phase),
            Some(&Phase::Starting)
        );
        assert_eq!(
            polkit.work(&placed()).described(),
            [
                "calls",
                "owners",
                "lock",
                "presentation",
                "agent[()](held, ())"
            ]
        );

        // once it was seen the helper runs and says what PAM asks
        polkit
            .presentation(Ok((1, Waited::Presented)), &mut ctx)
            .await;
        // the wait that ended is reaped, as the runtime does
        assert!(
            poll_fn(|cx| polkit.presentations.poll_join_next(cx))
                .await
                .is_some()
        );
        assert_eq!(
            polkit.work(&placed()).described(),
            ["calls", "owners", "lock", "helper", "agent[()](held, ())"]
        );
        let (generation, heard) = poll_fn(|cx| polkit.heard.poll_recv(cx)).await.unwrap();
        polkit.helper_said((generation, heard), &mut ctx).await;
        assert_matches!(
            ctx.published()
                .request
                .as_ref()
                .map(|request| &request.phase),
            Some(Phase::Prompt(_))
        );
    }

    #[tokio::test]
    async fn a_call_while_no_window_places_the_agent_is_cancelled() {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        let dir = TempDir::new().unwrap();
        let (mut polkit, mut ctx) = started(&bus, &dir, Script::ui([])).await;
        let (outcome, answer) = oneshot::channel();
        polkit
            .call(
                Call::Begin {
                    entry: entry("cookie-1"),
                    outcome,
                },
                &mut ctx,
            )
            .await;
        assert_eq!(answer.await, Ok(Outcome::Cancelled));
        assert_eq!(ctx.published().request, None);
    }

    #[tokio::test]
    async fn without_a_helper_the_start_fails_as_unavailable() {
        let bus = PrivateBus::start();
        let config = PolkitConfig::new(
            Backends {
                system_bus: bus.address.clone(),
                session: Some("c7".into()),
                helper: Helper::Program(PathBuf::from("/nonexistent/polkit-agent-helper-1")),
            },
            Script::ui([]),
        );
        let error = Polkit::start(&config, &mut Ctx::detached())
            .await
            .unwrap_err();
        assert_matches!(error, Error::NoHelper { .. });
    }

    #[tokio::test]
    async fn a_wait_that_gave_up_for_another_request_cancels_nothing() {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        let dir = TempDir::new().unwrap();
        let (mut polkit, mut ctx) = started(&bus, &dir, Script::ui([None])).await;
        ctx.set_needs(&placed());
        let (outcome, _answer) = oneshot::channel();
        polkit
            .call(
                Call::Begin {
                    entry: entry("cookie-1"),
                    outcome,
                },
                &mut ctx,
            )
            .await;
        polkit
            .presentation(Ok((99, Waited::Nobody)), &mut ctx)
            .await;
        assert!(ctx.published().request.is_some());
    }

    async fn heard(polkit: &mut Polkit) -> Option<(u64, Heard)> {
        poll_fn(|cx| polkit.heard.poll_recv(cx)).await
    }

    #[tokio::test]
    async fn a_helper_reads_until_its_verdict_and_stop_ends_it() {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        let dir = TempDir::new().unwrap();
        let (mut polkit, _ctx) = started(&bus, &dir, Script::ui([])).await;
        let user = UserName("alice".into());
        let cookie = Cookie("cookie-1".into());

        polkit.start_helper(1, &user, &cookie).await.unwrap();
        assert_matches!(
            heard(&mut polkit).await,
            Some((1, Heard::Line(Line::Prompt(_))))
        );
        let Some(session) = &mut polkit.helper else {
            panic!("the helper runs");
        };
        session.writer.secret(&Secret::from("pw")).await.unwrap();
        assert_matches!(
            heard(&mut polkit).await,
            Some((1, Heard::Line(Line::Success)))
        );
        let Some(session) = polkit.helper.take() else {
            panic!("the helper runs");
        };
        timeout(Duration::from_secs(5), session.reader)
            .await
            .expect("the reader ends with the verdict")
            .unwrap();

        polkit.start_helper(2, &user, &cookie).await.unwrap();
        polkit.stop();
        assert!(polkit.helper.is_none());
    }
    fn config(bus: &PrivateBus, helper: Helper) -> PolkitConfig {
        PolkitConfig::new(
            Backends {
                system_bus: bus.address.clone(),
                session: Some("c7".into()),
                helper,
            },
            Script::ui([]),
        )
    }

    fn waiting_for(
        retry: RetryWhen,
    ) -> impl Future<Output = Result<(), atria_core::actor::WatchError>> {
        retry.into_wait().expect("it waits for something")
    }

    #[tokio::test(start_paused = true)]
    async fn another_agent_is_looked_for_again_after_the_recheck_period() {
        let bus = PrivateBus::start();
        let config = config(&bus, Helper::Program(PathBuf::from("/nonexistent/helper")));
        let wait = waiting_for(Polkit::retry_when(&config, &Error::AgentExists));
        let mut wait = std::pin::pin!(wait);
        assert!(
            timeout(Duration::from_secs(29), wait.as_mut())
                .await
                .is_err()
        );
        timeout(Duration::from_secs(2), wait)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn any_other_cause_waits_for_polkitd_and_then_for_logind() {
        let bus = PrivateBus::start();
        let config = config(&bus, Helper::Program(PathBuf::from("/nonexistent/helper")));
        let cause = Error::Session {
            source: Box::new(zbus::Error::Failure("x".into())),
        };
        let wait = waiting_for(Polkit::retry_when(&config, &cause));
        let mut wait = std::pin::pin!(wait);
        assert!(
            timeout(Duration::from_millis(300), wait.as_mut())
                .await
                .is_err(),
            "neither is there"
        );
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        assert!(
            timeout(Duration::from_millis(300), wait.as_mut())
                .await
                .is_err(),
            "logind is missing still"
        );
        let _logind = atria_headless_fakes::logind::Logind::start(
            &bus.address,
            atria_headless_fakes::logind::Logind::permissive(),
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(5), wait)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_missing_helper_is_waited_for_in_the_directories_it_could_appear_in() {
        let bus = PrivateBus::start();
        let root = TempDir::new().unwrap();
        let directory = root.path().join("libexec");
        let program = directory.join("helper");
        let config = config(&bus, Helper::Program(program.clone()));
        let cause = Error::NoHelper {
            reason: "none".into(),
        };
        let wait = waiting_for(Polkit::retry_when(&config, &cause));
        let mut wait = std::pin::pin!(wait);
        assert!(
            timeout(Duration::from_millis(300), wait.as_mut())
                .await
                .is_err()
        );
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(&program, "").unwrap();
        timeout(Duration::from_secs(5), wait)
            .await
            .unwrap()
            .unwrap();
    }
}
