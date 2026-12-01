//! The [`Pinentry`] service: shows gpg-agent's passphrase and PIN requests in the windows and
//! answers them from the user's actions.
//!
//! Nothing waits on a peer: connections, Secret Service visits and saves are tasks of their own
//! whose results come back as items. Binding the socket is a local system call.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::{Future, ready};
use std::io;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use atria_core::actor::{
    Attempt, Ctx, Done, Failure, Needs, PollNext, RetryWhen, Service, Surface, Work,
};
use atria_core::ui::{LockState, Ui};
use atria_core::{runtime_dir, spawn_blocking_as};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::unix::SocketAddr;
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::{self, AbortHandle, JoinError, JoinSet};
use tokio::time::Instant;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::Error;
use crate::client;
use crate::request::{Ask, Mode, Reply, Secret, ToProgram, ToShell};
use crate::secret_service::{self, Rest};
use crate::state::{PinentryState, Request};
use crate::view::{
    Answer, Cancel, CheckQuality, Confirm, PinentryAgent, PinentryFailureReason, PinentryView,
    StopTimeout, mismatch, refused, request_number,
};

/// Deleting and saving in the Secret Service take turns.
type Writes = Arc<tokio::sync::Mutex<()>>;

/// Events from the connections: a few at a time.
const EVENT_QUEUE: usize = 16;
/// How long after the last `CheckQuality` the check is sent to gpg-agent: each one carries the
/// passphrase typed so far, so a key per check would be a stream of the passphrase's prefixes.
pub const QUALITY_PAUSE: Duration = Duration::from_millis(300);
/// The reason a request is refused for when the shell stops listening.
const NOBODY_SHOWS: &str = "the shell has no window that shows pinentry requests";

/// Where the service listens and looks. Explicit, so that a test can't reach the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The socket the pinentry program connects to.
    pub socket: PathBuf,
    /// The D-Bus address of the session bus, where the Secret Service may hold the passphrase of
    /// a request (see [`Pinentry`]); `None` never looks.
    pub session_bus: Option<String>,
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

/// The service's backends, the [`Ui`] the session lock is reported through, and what outlives a
/// run. A clone shares what outlives a run.
#[derive(Debug, Clone)]
pub struct PinentryConfig {
    backends: Option<Backends>,
    ui: Ui,
    kept: Arc<Kept>,
}

impl PinentryConfig {
    /// The config for `backends`, which a test gives its own socket and session bus.
    #[must_use]
    pub fn new(backends: Backends, ui: Ui) -> Self {
        Self::with(Some(backends), ui)
    }

    /// The machine's own: the socket in the shell's per-display runtime directory, and the session
    /// bus. Without a runtime directory the service is unavailable, not configured.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        let socket = runtime_dir::display_dir_from_env().map(|dir| client::socket_in(&dir));
        Self::with(
            socket.map(|socket| Backends {
                socket,
                session_bus: Some(atria_dbus::session_bus_address()),
            }),
            ui,
        )
    }

    fn with(backends: Option<Backends>, ui: Ui) -> Self {
        Self {
            backends,
            ui,
            kept: Arc::new(Kept {
                last_id: AtomicU64::new(0),
                locked: AtomicBool::new(true),
            }),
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

/// Whether the session is locking or locked: a refused lock holds nothing.
fn is_locked(state: LockState) -> bool {
    matches!(state, LockState::Locking | LockState::Locked)
}

/// What the connections tell the actor.
#[derive(Debug)]
enum Event {
    Ask {
        connection: u64,
        ask: Box<Ask>,
        requested_by: Option<String>,
        down: mpsc::Sender<ToProgram>,
    },
    Quality {
        connection: u64,
        score: i32,
    },
    Gone {
        connection: u64,
    },
}

/// A request whose passphrase is being looked up in the Secret Service.
struct Lookup {
    connection: u64,
    ask: Ask,
    requested_by: Option<String>,
    down: mpsc::Sender<ToProgram>,
    /// Seconds since the epoch at which the request gives up, counted from its arrival.
    ends_at: Option<u64>,
    /// When the request gives up, counted from its arrival.
    deadline: Option<Instant>,
    found: Option<Secret>,
    /// What the passphrase would be stored under: the request's cache key, kept out of the
    /// published request.
    key: Option<String>,
    /// Whether a Secret Service answered.
    present: bool,
    /// The deletion of a refused passphrase that outlasts the dialog's wait for it.
    rest: Option<Rest>,
}

/// What a request's first visit to the Secret Service does.
#[derive(Clone, Copy)]
enum Visit {
    /// Looks the passphrase up.
    Lookup,
    /// Deletes what is stored under the key.
    Clear,
}

/// The lookups in flight: a task per request, and the one a connection's request waits for.
#[derive(Default)]
struct Lookups {
    tasks: JoinSet<Lookup>,
    handles: HashMap<u64, AbortHandle>,
}

impl Lookups {
    /// Visits the Secret Service at `address` for `request`, which carries the answer. Deleting
    /// and saving take their turns among `writes`.
    fn start(
        &mut self,
        address: String,
        key: String,
        visit: Visit,
        mut request: Lookup,
        writes: Writes,
    ) {
        let connection = request.connection;
        let handle = self.tasks.spawn(async move {
            match visit {
                Visit::Lookup => {
                    let found = secret_service::lookup(&address, &key, request.deadline).await;
                    request.found = found.secret;
                    request.present = found.present;
                }
                Visit::Clear => {
                    let cleared = secret_service::clear(&address, &key, writes).await;
                    request.present = cleared.present;
                    request.rest = cleared.rest;
                }
            }
            request.key = Some(key);
            request
        });
        self.handles.insert(connection, handle);
    }

    /// Drops the lookup of `connection`'s request, if there is one: its answer is not wanted.
    fn abort(&mut self, connection: u64) {
        if let Some(handle) = self.handles.remove(&connection) {
            handle.abort();
        }
    }

    fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// The lookup that ended, unless it was aborted or replaced meanwhile.
    fn finished(&mut self, done: Result<(task::Id, Lookup), JoinError>) -> Option<Lookup> {
        let (id, lookup) = done.ok()?;
        let current = self.handles.get(&lookup.connection)?.id() == id;
        current.then(|| {
            self.handles.remove(&lookup.connection);
            lookup
        })
    }

    async fn shutdown(&mut self) {
        self.tasks.shutdown().await;
        self.handles.clear();
    }
}

impl PollNext for Lookups {
    type Item = Lookup;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Lookup>> {
        loop {
            match self.tasks.poll_join_next_with_id(cx) {
                Poll::Ready(Some(done)) => {
                    if let Some(lookup) = self.finished(done) {
                        return Poll::Ready(Some(lookup));
                    }
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// `ask` without its cache key, and the key if the Secret Service has to do with the request: a
/// passphrase request that asks for no new passphrase (which gpg-agent hasn't checked, so it isn't
/// stored). It is looked up when it carries no error; with one the last answer was refused, and a
/// stored one would be refused again.
fn split_key(mut ask: Ask) -> (Ask, Option<String>) {
    let key = ask.cache_key.take();
    let kept = ask.mode() == Mode::Pin && ask.repeat.is_none();
    (ask, key.filter(|_| kept))
}

/// A request waiting or shown.
#[derive(Debug)]
struct Queued {
    id: u64,
    connection: u64,
    ask: Ask,
    down: mpsc::Sender<ToProgram>,
    ends_at: Option<u64>,
    quality: Option<i32>,
    requested_by: Option<String>,
    /// The key to store the passphrase under; `Some` only while the dialog offers to.
    store_key: Option<String>,
    /// The passphrase went to gpg-agent, which checks it: the request stays shown, taking no
    /// more actions, until the connection's next command or its end.
    answered: bool,
}

/// A passphrase to save in the Secret Service once it went back to gpg-agent.
struct Store {
    key: String,
    pin: Secret,
}

/// A quality check that waits for a pause in typing.
#[derive(Debug)]
struct PendingQuality {
    request: u64,
    secret: Secret,
    due: Instant,
}

#[derive(Debug)]
struct Queue {
    kept: Arc<Kept>,
    requests: VecDeque<Queued>,
    quality: Option<PendingQuality>,
    /// The answers gpg-agent checks, by the connection they went to: each ends when the
    /// connection asks again (a refusal carries gpg-agent's error) or goes.
    tries: HashMap<u64, Attempt<PinentryFailureReason>>,
}

impl Queue {
    fn new(kept: Arc<Kept>) -> Self {
        Self {
            kept,
            requests: VecDeque::new(),
            quality: None,
            tries: HashMap::new(),
        }
    }

    /// What the windows show: nothing while `locked`, whatever waits.
    fn state(&self, locked: bool) -> PinentryState {
        if locked {
            return PinentryState::default();
        }
        PinentryState {
            request: self.requests.front().map(|front| Request {
                id: front.id,
                ask: front.ask.clone(),
                quality: front.quality,
                ends_at: front.ends_at,
                requested_by: front.requested_by.clone(),
                store_offered: front.store_key.is_some(),
            }),
            queued: u32::try_from(self.requests.len().saturating_sub(1)).unwrap_or(u32::MAX),
        }
    }

    fn push(
        &mut self,
        connection: u64,
        ask: Ask,
        requested_by: Option<String>,
        down: mpsc::Sender<ToProgram>,
        store_key: Option<String>,
        ends_at: Option<u64>,
    ) {
        // a program asks again only after the answer; an older request of the connection is dead,
        // and its answer was checked: refused where gpg-agent says so in the new request
        self.requests
            .retain(|queued| queued.connection != connection);
        if let Some(pending) = self.tries.remove(&connection) {
            if ask.error.is_empty() {
                pending.done();
            } else {
                pending.fail(refused(&ask.error));
            }
        }
        let id = self
            .kept
            .last_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        self.requests.push_back(Queued {
            id,
            connection,
            ask,
            down,
            ends_at,
            quality: None,
            requested_by,
            store_key,
            answered: false,
        });
    }

    /// Takes a request from a program: a lookup starts for one that may be answered from the Secret
    /// Service at `session_bus`, and any other is queued.
    fn arrive(
        &mut self,
        lookups: &mut Lookups,
        session_bus: Option<&str>,
        mut request: Lookup,
        writes: Writes,
    ) {
        let (ask, key) = split_key(request.ask);
        request.ask = ask;
        lookups.abort(request.connection);
        if let Some((key, address)) = key.zip(session_bus) {
            let visit = if request.ask.error.is_empty() {
                Visit::Lookup
            } else {
                Visit::Clear
            };
            lookups.start(address.to_owned(), key, visit, request, writes);
        } else {
            self.push(
                request.connection,
                request.ask,
                request.requested_by,
                request.down,
                None,
                request.ends_at,
            );
        }
    }

    /// Ends a lookup: its secret answers the program, or the request is queued when there is none.
    fn answer_or_push(&mut self, lookup: Lookup) {
        if let Some(pin) = lookup.found {
            debug!(
                connection = lookup.connection,
                "answered from the Secret Service"
            );
            let answer = ToProgram::Answer(Reply::Pin {
                pin,
                repeated: false,
            });
            if lookup.down.try_send(answer).is_err() {
                debug!("the pinentry program left before its answer");
            }
        } else {
            self.push(
                lookup.connection,
                lookup.ask,
                lookup.requested_by,
                lookup.down,
                lookup.key.filter(|_| lookup.present),
                lookup.ends_at,
            );
        }
    }

    /// Answers the request being asked, and returns the connection that took the answer, `None`
    /// when the program left before. A passphrase leaves the request shown until gpg-agent asks
    /// again or ends; any other answer ends it.
    fn answer(&mut self, answer: Reply) -> Option<u64> {
        self.quality = None;
        // a passphrase is checked by gpg-agent, which then asks again or ends: the request stays
        // shown until it does, so a dialog doesn't hide between the answer and the verdict
        if matches!(answer, Reply::Pin { .. }) {
            let front = self.requests.front_mut()?;
            if front.down.try_send(ToProgram::Answer(answer)).is_err() {
                debug!("the pinentry program left before its answer");
                self.requests.pop_front();
                return None;
            }
            front.answered = true;
            return Some(front.connection);
        }
        let front = self.requests.pop_front()?;
        if front.down.try_send(ToProgram::Answer(answer)).is_err() {
            debug!("the pinentry program left before its answer");
            return None;
        }
        Some(front.connection)
    }

    /// The request being asked, if it is request `id` and no answer went yet: what is typed for
    /// another request is dropped.
    fn asked(&mut self, id: u64) -> Option<&mut Queued> {
        let front = self
            .requests
            .front_mut()
            .filter(|front| front.id == id && !front.answered);
        if front.is_none() {
            debug!(id, "an action for another request: dropped");
        }
        front
    }

    /// Answers a [`Mode::Pin`] request: the passphrase to save after it was answered, if the user
    /// asked for that, and the connection that took the answer (`None` where the program left).
    /// The refusal is why nothing was answered.
    fn respond(
        &mut self,
        id: u64,
        pin: Secret,
        repeated: &Secret,
        store: bool,
    ) -> Result<(Option<Store>, Option<u64>), Failure<PinentryFailureReason>> {
        let Some(front) = self.asked(id) else {
            return Err(Failure::new(
                PinentryFailureReason::NotFound,
                "that request isn't the one being asked",
            ));
        };
        if front.ask.mode() != Mode::Pin {
            debug!(mode = ?front.ask.mode(), "an answer that doesn't fit the request: dropped");
            return Err(Failure::new(
                PinentryFailureReason::Invalid,
                "the request asks for no passphrase",
            ));
        }
        if front.ask.repeat.is_some() && pin != *repeated {
            return Err(mismatch(&front.ask.repeat_error));
        }
        let repeat = front.ask.repeat.is_some();
        let to_store = front.store_key.take().filter(|_| store).map(|key| Store {
            key,
            pin: pin.clone(),
        });
        let connection = self.answer(Reply::Pin {
            pin,
            repeated: repeat,
        });
        Ok((to_store, connection))
    }

    /// Ends every answer gpg-agent was checking, for a connection that is gone or the agent that
    /// stopped listening.
    fn end_tries(&mut self, failure: Option<&str>) {
        for (_, pending) in self.tries.drain() {
            match failure {
                Some(detail) => pending.fail(Failure::new(PinentryFailureReason::Failed, detail)),
                None => pending.done(),
            }
        }
    }

    /// Answers a [`Mode::Confirm`] request: OK for `true`, the third button for `false`; OK of a
    /// [`Mode::Message`] request.
    fn confirm(&mut self, id: u64, ok: bool) {
        let Some(front) = self.asked(id) else {
            return;
        };
        match (ok, front.ask.mode()) {
            (true, Mode::Confirm | Mode::Message) => {
                self.answer(Reply::Confirmed);
            }
            (false, Mode::Confirm) => {
                self.answer(Reply::NotConfirmed);
            }
            (_, mode) => debug!(?mode, "a choice that doesn't fit the request: dropped"),
        }
    }

    fn cancel(&mut self, id: u64) {
        if self.asked(id).is_some() {
            self.answer(Reply::Cancelled);
        }
    }

    /// Ends the timeout of the request being asked, and tells its program.
    fn stop_timeout(&mut self, id: u64) {
        let Some(front) = self.asked(id) else {
            return;
        };
        if front.ends_at.take().is_some() && front.down.try_send(ToProgram::StopTimeout).is_err() {
            debug!("a stopped timeout the program couldn't take");
        }
    }

    /// Asks for a quality check of `secret`, sent once typing pauses.
    fn check_quality(&mut self, id: u64, secret: Secret) {
        let Some(front) = self.asked(id) else {
            return;
        };
        if front.ask.mode() == Mode::Pin && front.ask.quality_bar.is_some() {
            self.quality = Some(PendingQuality {
                request: id,
                secret,
                due: Instant::now() + QUALITY_PAUSE,
            });
        } else {
            debug!("a quality check the request has no bar for: dropped");
        }
    }

    /// Records gpg-agent's `score` for the request being asked, if it is `connection`'s.
    fn set_quality(&mut self, connection: u64, score: i32) {
        if let Some(front) = self.requests.front_mut()
            && front.connection == connection
        {
            front.quality = Some(score);
        }
    }

    /// When the pending quality check is due.
    fn quality_due(&self) -> Option<Instant> {
        self.quality.as_ref().map(|pending| pending.due)
    }

    /// Sends the pending quality check to the program, if its request is still the one asked.
    fn send_quality(&mut self) {
        let Some(pending) = self.quality.take() else {
            return;
        };
        if let Some(front) = self.requests.front()
            && front.id == pending.request
            && front
                .down
                .try_send(ToProgram::CheckQuality(pending.secret))
                .is_err()
        {
            debug!("a quality check the program couldn't take");
        }
    }

    fn refuse_all(&mut self, reason: &str) {
        while !self.requests.is_empty() {
            self.answer(Reply::Refused(reason.to_owned()));
        }
    }
}

/// The socket, as a source of connections.
struct Listener(UnixListener);

impl PollNext for Listener {
    type Item = io::Result<(UnixStream, SocketAddr)>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_accept(cx).map(Some)
    }
}

/// Listens for the pinentry program while [`PinentryAgent`] is placed and shows its requests one
/// at a time, in the order they are queued; one whose passphrase is stored is answered without
/// showing it.
///
/// The socket is [`Backends::socket`], mode 0600, and only connections of the same user are
/// served. A request whose program leaves is dropped. Requests that wait when the agent stops
/// being placed are refused, so gpg doesn't wait for a dialog nobody sees.
///
/// A passphrase request that carries a cache key, which gpg-agent sends when it allows external
/// caches, is first looked up in the Secret Service on the session bus under schema
/// `org.gnupg.Passphrase` and attribute `keygrip`, as pinentry-gnome3 does. A stored, unlocked
/// item answers it without a window.
///
/// - A request for a new passphrase, or one that carries an error because the last answer was
///   refused, is never looked up.
/// - A locked item is unlocked through the password manager's own prompt, which may show before
///   the request does. The lookup waits for it until the request's timeout is up, without end if
///   it has none.
/// - A missing Secret Service (found out within a second), a cancelled unlock or a failure shows
///   the request as usual.
/// - A request that carries an error first deletes the unlocked items stored for its key, through
///   the password manager's confirmation where it asks for one. The dialog waits a second for
///   that, and the deletion goes on in the background.
/// - While a Secret Service is there, a passphrase request offers to save the typed one
///   ([`Request::store_offered`]). The save runs after the passphrase went back to gpg-agent,
///   once earlier deletions are done.
///
/// Fails with:
///
/// - [`Error::NoRuntimeDir`], when the shell has no runtime directory:
///   [`Recovery::Unavailable`](atria_core::Recovery), for good;
/// - [`Error::Bind`] when the socket can't be made: [`Recovery::Retry`](atria_core::Recovery).
pub struct Pinentry {
    backends: Backends,
    lock: mpsc::UnboundedReceiver<LockState>,
    locked: bool,
    /// The socket, while a window places the agent.
    listener: Option<Listener>,
    events_sender: mpsc::Sender<Event>,
    events: mpsc::Receiver<Event>,
    connections: JoinSet<()>,
    last_connection: u64,
    lookups: Lookups,
    stores: JoinSet<()>,
    writes: Writes,
    queue: Queue,
}

impl fmt::Debug for Pinentry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pinentry")
            .field("listening", &self.listener.is_some())
            .finish_non_exhaustive()
    }
}

impl Service for Pinentry {
    const NAME: &'static str = "pinentry";
    type Config = PinentryConfig;
    type State = PinentryState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<PinentryView>()
            .failure::<PinentryFailureReason>()
            .action(Self::answer)
            .action(Self::confirm)
            .action(Self::check_quality)
            .action(Self::stop_timeout)
            .action(Self::cancel)
            .activity::<PinentryAgent>();
    }

    fn start(
        config: &PinentryConfig,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Error>> {
        let Some(backends) = config.backends.clone() else {
            return ready(Err(Error::NoRuntimeDir));
        };
        let (events_sender, events) = mpsc::channel(EVENT_QUEUE);
        let pinentry = Self {
            backends,
            // the watch reports the lock at once; until then the session counts as locked
            lock: config.follow_lock(),
            locked: config.kept.locked.load(Ordering::Relaxed),
            listener: None,
            events_sender,
            events,
            connections: JoinSet::new(),
            last_connection: 0,
            lookups: Lookups::default(),
            stores: JoinSet::new(),
            writes: Arc::default(),
            queue: Queue::new(Arc::clone(&config.kept)),
        };
        ctx.publish(pinentry.queue.state(pinentry.locked));
        ready(Ok(pinentry))
    }

    /// The lock, always; the socket and what the requests need while it is listening, which is
    /// while a counting `Logic` window places [`PinentryAgent`]: the program's connections, the
    /// lookups and saves in flight, and the quality check once typing pauses.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("lock", |pinentry| &mut pinentry.lock, Self::lock_changed);
        if self.listener.is_some() {
            work.events(
                "incoming",
                |pinentry| &mut pinentry.listener,
                Self::accepted,
            )
            .events("requests", |pinentry| &mut pinentry.events, Self::event)
            .at("quality", self.queue.quality_due(), Self::send_quality);
            if !self.connections.is_empty() {
                work.events(
                    "connections",
                    |pinentry| &mut pinentry.connections,
                    Self::task_ended,
                );
            }
            if !self.lookups.is_empty() {
                work.events(
                    "lookups",
                    |pinentry| &mut pinentry.lookups,
                    Self::lookup_ended,
                );
            }
            if !self.stores.is_empty() {
                work.events("saves", |pinentry| &mut pinentry.stores, Self::task_ended);
            }
        }
        if needs.placed::<PinentryAgent>().is_some() {
            work.hold("agent", Self::listen, Self::leave);
        }
        work
    }

    fn retry_when(_config: &PinentryConfig, _cause: &Error) -> RetryWhen {
        RetryWhen::never()
    }
}

impl Pinentry {
    fn answer(&mut self, answer: Answer, ctx: &mut Ctx<Self>) -> Done<PinentryFailureReason> {
        let Answer {
            request_id,
            secret,
            repeated,
            store,
        } = answer;
        let (to_store, connection) =
            self.queue
                .respond(request_number(&request_id), secret, &repeated, store)?;
        self.save(to_store);
        self.settle(ctx);
        let Some(connection) = connection else {
            return Err(Failure::new(
                PinentryFailureReason::Failed,
                "the pinentry program left before its answer",
            ));
        };
        // gpg-agent's check ends the attempt: its next request, or the program's end
        self.queue.tries.insert(connection, ctx.attempt());
        Ok(())
    }

    fn confirm(&mut self, confirm: Confirm, ctx: &mut Ctx<Self>) {
        let Confirm { request_id, ok } = confirm;
        self.queue.confirm(request_number(&request_id), ok);
        self.settle(ctx);
    }

    fn check_quality(&mut self, check: CheckQuality, ctx: &mut Ctx<Self>) {
        self.queue
            .check_quality(request_number(&check.request_id), check.secret);
        self.settle(ctx);
    }

    fn stop_timeout(&mut self, stop: StopTimeout, ctx: &mut Ctx<Self>) {
        let StopTimeout { request_id } = stop;
        self.queue.stop_timeout(request_number(&request_id));
        self.settle(ctx);
    }

    fn cancel(&mut self, cancel: Cancel, ctx: &mut Ctx<Self>) {
        let Cancel { request_id } = cancel;
        self.queue.cancel(request_number(&request_id));
        self.settle(ctx);
    }

    /// Listens for the pinentry program.
    fn listen(&mut self, _ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let socket = &self.backends.socket;
        let bind = |source| Error::Bind {
            path: socket.clone(),
            source,
        };
        // a socket left by a crashed shell; the IPC lock keeps one shell per display, so nobody
        // else is listening here
        if let Err(error) = std::fs::remove_file(socket)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(bind(error));
        }
        let listener = UnixListener::bind(socket).map_err(bind)?;
        std::fs::set_permissions(socket, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .map_err(bind)?;
        info!(socket = %socket.display(), "listening for pinentry requests");
        self.listener = Some(Listener(listener));
        Ok(())
    }

    /// Stops listening: the requests that wait are refused, so gpg doesn't wait for a dialog nobody
    /// sees, and what ran for them ends.
    async fn leave(&mut self, ctx: &mut Ctx<Self>) {
        self.queue.refuse_all(NOBODY_SHOWS);
        self.queue
            .end_tries(Some("the shell stopped listening for the pinentry program"));
        self.lookups.shutdown().await;
        self.stores.shutdown().await;
        self.connections.shutdown().await;
        self.listener = None;
        if let Err(error) = std::fs::remove_file(&self.backends.socket) {
            debug!(
                error = &error as &dyn std::error::Error,
                "removing the socket"
            );
        }
        self.settle(ctx);
    }

    /// Publishes what the windows show.
    fn settle(&self, ctx: &mut Ctx<Self>) {
        ctx.publish(self.queue.state(self.locked));
    }

    /// Saves the passphrase of a request that went back, if the user asked for that and a Secret
    /// Service may be there.
    fn save(&mut self, store: Option<Store>) {
        let Some((store, address)) = store.zip(self.backends.session_bus.as_deref()) else {
            return;
        };
        let address = address.to_owned();
        let writes = Arc::clone(&self.writes);
        self.stores.spawn(async move {
            secret_service::store(&address, &store.key, store.pin, writes).await;
        });
    }

    /// The session starts locking or is unlocked: requests are held meanwhile, none is shown, for
    /// a dialog mapped under the lock would be armed by the unlock, and a stray key would answer
    /// it.
    fn lock_changed(&mut self, state: LockState, ctx: &mut Ctx<Self>) {
        self.locked = is_locked(state);
        self.settle(ctx);
    }

    /// A pinentry program connected.
    fn accepted(&mut self, accepted: io::Result<(UnixStream, SocketAddr)>, _ctx: &mut Ctx<Self>) {
        match accepted {
            Ok((stream, _address)) => {
                self.last_connection += 1;
                self.connections.spawn(serve(
                    stream,
                    self.last_connection,
                    self.events_sender.clone(),
                ));
            }
            Err(error) => warn!(
                error = &error as &dyn std::error::Error,
                "accepting a pinentry connection"
            ),
        }
    }

    /// What a pinentry program's connection said.
    fn event(&mut self, event: Event, ctx: &mut Ctx<Self>) {
        match event {
            Event::Ask {
                connection,
                ask,
                requested_by,
                down,
            } => {
                debug!(connection, mode = ?ask.mode(), "a pinentry request");
                let timeout =
                    (ask.timeout > 0).then(|| Duration::from_secs(u64::from(ask.timeout)));
                let ends_at = timeout.map(|timeout| {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default();
                    now.as_secs().saturating_add(timeout.as_secs())
                });
                let request = Lookup {
                    connection,
                    ask: *ask,
                    requested_by,
                    down,
                    ends_at,
                    deadline: timeout.map(|timeout| Instant::now() + timeout),
                    found: None,
                    key: None,
                    present: false,
                    rest: None,
                };
                self.queue.arrive(
                    &mut self.lookups,
                    self.backends.session_bus.as_deref(),
                    request,
                    Arc::clone(&self.writes),
                );
            }
            Event::Quality { connection, score } => self.queue.set_quality(connection, score),
            Event::Gone { connection } => {
                if let Some(pending) = self.queue.tries.remove(&connection) {
                    pending.done();
                }
                self.lookups.abort(connection);
                self.queue
                    .requests
                    .retain(|queued| queued.connection != connection);
            }
        }
        self.settle(ctx);
    }

    /// A lookup ended: the request is answered from the Secret Service, or shown.
    fn lookup_ended(&mut self, mut lookup: Lookup, ctx: &mut Ctx<Self>) {
        if let Some(rest) = lookup.rest.take() {
            self.stores.spawn(rest);
        }
        self.queue.answer_or_push(lookup);
        self.settle(ctx);
    }

    /// A connection, a save or a deletion ended; what a connection left in the queue went with its
    /// `Gone`. Only a panic is news.
    fn task_ended(&mut self, ended: Result<(), JoinError>, _ctx: &mut Ctx<Self>) {
        if let Err(error) = ended
            && error.is_panic()
        {
            warn!("a task of the pinentry service panicked");
        }
    }

    fn send_quality(&mut self, _ctx: &mut Ctx<Self>) {
        self.queue.send_quality();
    }
}

/// Whether a peer's uid is the shell's own: `/proc/self`'s owner is root once the process isn't
/// dumpable, so the effective uid is what counts.
fn is_own_user(peer: u32, own: u32) -> bool {
    peer == own
}

/// One pinentry program's connection: its lines become events, the actor's answers become lines.
async fn serve(stream: UnixStream, connection: u64, events: mpsc::Sender<Event>) {
    if !stream
        .peer_cred()
        .is_ok_and(|peer| is_own_user(peer.uid(), rustix::process::geteuid().as_raw()))
    {
        warn!(connection, "a pinentry connection of another user: closed");
        return;
    }
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let (down_sender, mut down) = mpsc::channel(8);
    loop {
        let message = tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => match serde_json::from_str::<ToShell>(&line) {
                    Ok(message) => Some(message),
                    Err(error) => {
                        debug!(connection, error = &error as &dyn std::error::Error, "a line that isn't the protocol: closing");
                        break;
                    }
                },
                Ok(None) | Err(_) => break,
            },
            Some(message) = down.recv() => {
                if send(&mut write, &message).await.is_err() {
                    break;
                }
                None
            }
        };
        let event = match message {
            None => continue,
            Some(ToShell::Hello) => {
                if send(&mut write, &ToProgram::Welcome).await.is_err() {
                    break;
                }
                continue;
            }
            Some(ToShell::Ask(ask)) => Event::Ask {
                connection,
                requested_by: match ask.owner {
                    Some(pid) => Some(process_name(pid).await),
                    None => None,
                },
                ask,
                down: down_sender.clone(),
            },
            Some(ToShell::Quality(score)) => Event::Quality { connection, score },
        };
        if events.send(event).await.is_err() {
            return;
        }
    }
    // the actor may have stopped meanwhile; then nobody needs to hear it
    drop(events.send(Event::Gone { connection }).await);
}

/// The name of process `pid` as the kernel keeps it (`/proc/<pid>/comm`), read on the blocking pool
/// and cleaned of control characters, since the process chose it; the number where it can't be read
/// (the process is gone, or isn't visible to us).
async fn process_name(pid: u32) -> String {
    let read = spawn_blocking_as(&Handle::current(), "pinentry-peer", move || {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()
    })
    .await;
    read.ok()
        .flatten()
        .map(|name| name.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| pid.to_string())
}

async fn send(write: &mut tokio::net::unix::OwnedWriteHalf, message: &ToProgram) -> io::Result<()> {
    // the buffer is reserved for the longest line the message can make (JSON escapes a byte to at
    // most six) so it never moves, and the line is wiped when it is dropped
    let secret_length = match message {
        ToProgram::Answer(Reply::Pin { pin, .. }) | ToProgram::CheckQuality(pin) => {
            pin.expose().len()
        }
        _ => 0,
    };
    let mut line = Zeroizing::new(Vec::with_capacity(
        secret_length.saturating_mul(6).saturating_add(256),
    ));
    serde_json::to_writer(&mut *line, message).map_err(io::Error::other)?;
    line.push(b'\n');
    write.write_all(&line).await
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn a_connection_is_the_shells_own_when_its_uid_is_the_effective_one() {
        let own = rustix::process::geteuid().as_raw();
        assert!(is_own_user(own, own));
        assert!(!is_own_user(own.wrapping_add(1), own));
    }

    fn kept() -> Arc<Kept> {
        Arc::new(Kept {
            last_id: AtomicU64::new(0),
            locked: AtomicBool::new(false),
        })
    }

    fn push(queue: &mut Queue) {
        let (down, _answers) = mpsc::channel(1);
        queue.push(1, Ask::default(), None, down, None, None);
    }

    #[test]
    fn the_numbers_of_requests_are_one_count_across_queues() {
        let kept = kept();
        let mut first = Queue::new(Arc::clone(&kept));
        push(&mut first);
        let mut later = Queue::new(kept);
        push(&mut later);
        let id = |queue: &Queue| queue.requests.front().map(|queued| queued.id);
        assert_eq!((id(&first), id(&later)), (Some(1), Some(2)));
    }

    fn config(dir: &TempDir) -> PinentryConfig {
        PinentryConfig::new(
            Backends {
                socket: dir.path().join("pinentry.sock"),
                session_bus: None,
            },
            Ui::new(drop),
        )
    }

    fn placed() -> Needs<Pinentry> {
        Needs::default().place(PinentryAgent)
    }

    #[tokio::test]
    async fn work_listens_only_while_the_agent_is_placed() {
        let dir = TempDir::new().unwrap();
        let mut ctx = Ctx::detached();
        let mut pinentry = Pinentry::start(&config(&dir), &mut ctx).await.unwrap();
        assert_eq!(
            pinentry.work(&Needs::default()).described(),
            ["lock"],
            "nothing placed: nothing listens"
        );
        assert_eq!(
            pinentry.work(&placed()).described(),
            ["lock", "agent[()](held, ())"]
        );

        pinentry.listen(&mut ctx).unwrap();
        assert_eq!(
            pinentry.work(&placed()).described(),
            ["lock", "incoming", "requests", "agent[()](held, ())"]
        );
        pinentry.leave(&mut ctx).await;
        assert_eq!(pinentry.work(&Needs::default()).described(), ["lock"]);
        assert!(!dir.path().join("pinentry.sock").exists());
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_answer_reaches_the_program() {
        let dir = TempDir::new().unwrap();
        let mut ctx = Ctx::detached();
        let mut pinentry = Pinentry::start(&config(&dir), &mut ctx).await.unwrap();
        // the lock's first report would say this
        pinentry.locked = false;
        let (down, mut answers) = mpsc::channel(8);
        pinentry.event(
            Event::Ask {
                connection: 1,
                ask: Box::new(Ask {
                    mode: Some(Mode::Pin),
                    ..Ask::default()
                }),
                requested_by: None,
                down,
            },
            &mut ctx,
        );
        let id = ctx.published().request.as_ref().map(|request| request.id);
        assert_eq!(id, Some(1));

        pinentry
            .answer(
                Answer {
                    request_id: "1".into(),
                    secret: Secret::from("hunter2"),
                    repeated: Secret::from(""),
                    store: false,
                },
                &mut ctx,
            )
            .unwrap();
        // the answered request stays shown, until gpg-agent's next command or its end
        assert_eq!(
            ctx.published().request.as_ref().map(|request| request.id),
            Some(1)
        );
        pinentry.event(Event::Gone { connection: 1 }, &mut ctx);
        assert_eq!(ctx.published().request, None);
        assert_eq!(
            answers.try_recv().unwrap(),
            ToProgram::Answer(Reply::Pin {
                pin: Secret::from("hunter2"),
                repeated: false
            })
        );
    }
}
