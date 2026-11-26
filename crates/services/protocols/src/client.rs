//! The Wayland side: the objects bound for what is demanded, and the events that fill the books.
//!
//! Nothing here awaits except reading the socket ([`Wayland::readable`]); the service drives it.
//! A protocol is bound when something demands it and torn down when nothing does, and the whole
//! connection goes with the last demand.
//!
//! # Notes
//!
//! - **The connection loop** reads on an `AsyncFd`, and two things in it are easy to get wrong:
//!   libwayland's `read_events` reports a socket with nothing in it as success, so the closure asks
//!   the socket (`poll`, zero timeout) and returns `WouldBlock` when it is empty, or the descriptor
//!   stays ready and the loop spins at 100 % of a core; and the loop dispatches before it flushes,
//!   because dispatching queues requests (the next step of a transaction, a frame to capture) and
//!   nothing wakes the loop to send them later.

use atria_core::{EventCounter, event_counter};
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1;

mod capture;
mod clipboard;
mod data_control_dispatch;
mod foreign_toplevels;
mod gamma;
mod idle;
mod input_method;
mod output;
mod output_management;
mod virtual_keys;
mod workspace_manager;

pub(crate) use capture::Finished;
use clipboard::LiveClipboard;
use foreign_toplevels::LiveToplevels;
use idle::LiveIdle;
use output::Output;
use output_management::LiveOutputs;
use workspace_manager::LiveWorkspaces;

use crate::data_control::{Read, Reading};
use crate::gamma::GammaDemand;
use crate::state::{
    CaptureState, CaptureTarget, ClipboardState, GammaState, IdleState, InputMethodState,
    OutputsState, ProtocolsState, ToplevelsState, WorkspacesState,
};
use crate::{Command, Error, InputMethodPolicy};

/// What the windows, workspaces and idle timeouts of the shell want read now.
#[derive(Debug, Clone, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one wish per global, as the library has them"
)]
pub(crate) struct Demand {
    pub(crate) toplevels: bool,
    pub(crate) workspaces: bool,
    pub(crate) idle: BTreeSet<Duration>,
    pub(crate) outputs: bool,
    pub(crate) clipboard: bool,
    /// The quota of the history's unpinned text while it is kept.
    pub(crate) clipboard_history: Option<u64>,
    pub(crate) previews: Vec<CaptureTarget>,
    pub(crate) live_previews: Vec<CaptureTarget>,
    pub(crate) preview_interval: Option<Duration>,
    pub(crate) preview_size: Option<(u32, u32)>,
    pub(crate) still: bool,
    /// What the last still request asked for, and how many requests there were: a request is
    /// part of the demand, since the connection that serves it may not exist yet.
    pub(crate) still_target: Option<CaptureTarget>,
    pub(crate) still_requests: u64,
    /// How many of those a connection took up: a still is captured once per request, however
    /// often the connection is made again.
    pub(crate) still_taken: u64,
    /// Whether a window shows the gamma state: the connection stays, and the outputs are listed.
    pub(crate) gamma_display: bool,
    /// Whether a window wants the text fields of other clients, and whether the user allows
    /// typing into them.
    pub(crate) input_method: bool,
    pub(crate) input_method_policy: InputMethodPolicy,
    pub(crate) gamma: GammaDemand,
    /// Whether `gamma.all` is a `GammaLease`'s tint, for the state to show.
    pub(crate) gamma_leased: bool,
    /// Whether a request holds the still: from the request until a discard, or until a window
    /// that wanted the still doesn't any more.
    pub(crate) still_held: bool,
}

impl Demand {
    pub(crate) fn is_empty(&self) -> bool {
        !self.toplevels
            && !self.workspaces
            && self.idle.is_empty()
            && !self.outputs
            && !self.clipboard
            && self.clipboard_history.is_none()
            && !self.wants_capture()
            && !self.wants_gamma()
            && !self.wants_input_method()
    }

    /// Whether a window wants the text fields of other clients and the user allows it.
    pub(crate) fn wants_input_method(&self) -> bool {
        self.input_method && self.input_method_policy != InputMethodPolicy::Off
    }

    /// Whether anything keeps the gamma control bound: a window showing the outputs or a tint
    /// wanted.
    pub(crate) fn wants_gamma(&self) -> bool {
        self.gamma_display || !self.gamma.is_empty()
    }

    pub(crate) fn wants_still(&self) -> bool {
        self.still || self.still_held
    }

    pub(crate) fn wants_capture(&self) -> bool {
        !self.previews.is_empty() || self.wants_still()
    }
}

/// States that changed since the service last took them.
#[derive(Debug, Default)]
pub(crate) struct Updates {
    pub(crate) toplevels: Option<ToplevelsState>,
    pub(crate) workspaces: Option<WorkspacesState>,
    pub(crate) idle: Option<IdleState>,
    pub(crate) outputs: Option<OutputsState>,
    pub(crate) clipboard: Option<ClipboardState>,
    pub(crate) capture: Option<CaptureState>,
    pub(crate) gamma: Option<GammaState>,
    pub(crate) input_method: Option<InputMethodState>,
}

impl Updates {
    /// Every state as it is while nothing is bound.
    pub(crate) fn resting(policy: InputMethodPolicy) -> Self {
        Self {
            toplevels: Some(ToplevelsState::default()),
            workspaces: Some(WorkspacesState::default()),
            idle: Some(IdleState::default()),
            outputs: Some(OutputsState::default()),
            clipboard: Some(ClipboardState::default()),
            capture: Some(CaptureState::default()),
            gamma: Some(GammaState::default()),
            input_method: Some(InputMethodState::resting(policy)),
        }
    }

    /// Whether nothing changed.
    pub(crate) fn is_empty(&self) -> bool {
        self.toplevels.is_none()
            && self.workspaces.is_none()
            && self.idle.is_none()
            && self.outputs.is_none()
            && self.clipboard.is_none()
            && self.capture.is_none()
            && self.gamma.is_none()
            && self.input_method.is_none()
    }

    /// Puts what changed into `state`, sharing the rest with what it was.
    pub(crate) fn into_state(self, state: &mut ProtocolsState) {
        if let Some(part) = self.toplevels {
            state.toplevels = Arc::new(part);
        }
        if let Some(part) = self.workspaces {
            state.workspaces = Arc::new(part);
        }
        if let Some(part) = self.idle {
            state.idle = Arc::new(part);
        }
        if let Some(part) = self.outputs {
            state.outputs = Arc::new(part);
        }
        if let Some(part) = self.clipboard {
            state.clipboard = Arc::new(part);
        }
        if let Some(part) = self.capture {
            state.capture = Arc::new(part);
        }
        if let Some(part) = self.gamma {
            state.gamma = Arc::new(part);
        }
        if let Some(part) = self.input_method {
            state.input_method = Arc::new(part);
        }
    }
}

/// Which protocols the compositor advertises, read from its registry without binding any of
/// them: binding a manager makes the compositor send its whole state, which is what a wish pays
/// for. It says what each global's `supported` is while nothing is wanted.
#[expect(
    clippy::struct_excessive_bools,
    reason = "one answer for each global, which a flag set would only rename"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Support {
    toplevels: bool,
    workspaces: bool,
    idle: bool,
    outputs: bool,
    clipboard: bool,
    capture: bool,
    capture_toplevels: bool,
    gamma: bool,
}

impl Support {
    /// What `globals` advertises, at the versions the service binds.
    fn advertised(globals: &GlobalList) -> Self {
        globals.contents().with_list(|list| {
            let has = |interface: &str, version: u32| {
                list.iter()
                    .any(|global| global.interface == interface && global.version >= version)
            };
            let seat = has("wl_seat", 1);
            let ext_capture = has("ext_image_copy_capture_manager_v1", 1) && has("wl_shm", 1);
            Self {
                toplevels: has("ext_foreign_toplevel_list_v1", 1)
                    || has("zwlr_foreign_toplevel_manager_v1", 1),
                workspaces: has("ext_workspace_manager_v1", 1),
                idle: seat && has("ext_idle_notifier_v1", 1),
                outputs: has("zwlr_output_manager_v1", 1),
                clipboard: seat
                    && (has("ext_data_control_manager_v1", 1)
                        || has("zwlr_data_control_manager_v1", 1)),
                capture: ext_capture || (has("zwlr_screencopy_manager_v1", 3) && has("wl_shm", 1)),
                capture_toplevels: ext_capture
                    && has("ext_foreign_toplevel_image_capture_source_manager_v1", 1),
                gamma: has("zwlr_gamma_control_manager_v1", 1),
            }
        })
    }

    /// Sets the answer of every part of `state` to what the compositor advertises.
    pub(crate) fn apply(self, state: &mut ProtocolsState) {
        macro_rules! set {
            ($part:ident, $advertised:expr) => {
                if state.$part.supported != Some($advertised) {
                    Arc::make_mut(&mut state.$part).supported = Some($advertised);
                }
            };
        }
        set!(toplevels, self.toplevels);
        set!(workspaces, self.workspaces);
        set!(idle, self.idle);
        set!(outputs, self.outputs);
        set!(clipboard, self.clipboard);
        set!(capture, self.capture);
        set!(gamma, self.gamma);
        if state.capture.toplevels_supported != self.capture_toplevels {
            Arc::make_mut(&mut state.capture).toplevels_supported = self.capture_toplevels;
        }
    }

    /// Fills in the answer of every state that has none, the ones nothing wants.
    pub(crate) fn rest(self, updates: &mut Updates) {
        fn answer(supported: &mut Option<bool>, advertised: bool) {
            supported.get_or_insert(advertised);
        }
        if let Some(state) = &mut updates.toplevels {
            answer(&mut state.supported, self.toplevels);
        }
        if let Some(state) = &mut updates.workspaces {
            answer(&mut state.supported, self.workspaces);
        }
        if let Some(state) = &mut updates.idle {
            answer(&mut state.supported, self.idle);
        }
        if let Some(state) = &mut updates.outputs {
            answer(&mut state.supported, self.outputs);
        }
        if let Some(state) = &mut updates.clipboard {
            answer(&mut state.supported, self.clipboard);
        }
        if let Some(state) = &mut updates.capture {
            if state.supported.is_none() {
                state.toplevels_supported = self.capture_toplevels;
            }
            answer(&mut state.supported, self.capture);
        }
        if let Some(state) = &mut updates.gamma {
            answer(&mut state.supported, self.gamma);
        }
    }
}

/// A connection to the compositor with what is bound on it.
#[derive(Debug)]
pub(crate) struct Wayland {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    socket: AsyncFd<OwnedFd>,
    /// Reads of the selection that ended, from the tasks that made them.
    pub(crate) reads: mpsc::UnboundedReceiver<ReadDone>,
    /// Capture tasks that ended.
    pub(crate) captures: mpsc::UnboundedReceiver<Finished>,
}

/// A read of the selection that ended, from the task that made it.
#[derive(Debug)]
pub(crate) struct ReadDone {
    generation: u64,
    reading: Reading,
    read: Read,
}

impl Wayland {
    /// Connects to the compositor at `socket` and reads its globals.
    ///
    /// The globals' round trip runs on the blocking pool: it waits for the compositor.
    pub(crate) async fn connect(socket: &Path) -> Result<Self, Error> {
        let stream = UnixStream::connect(socket).await.map_err(connect_error)?;
        let stream = stream.into_std().map_err(connect_error)?;
        let conn = Connection::from_socket(stream).map_err(connect_error)?;
        let (globals, queue) = atria_core::spawn_blocking({
            let conn = conn.clone();
            move || registry_queue_init::<Client>(&conn)
        })
        .await
        .map_err(connect_error)?
        .map_err(connect_error)?;
        // a descriptor of its own, so that the reactor owns what it polls
        let poll = conn
            .backend()
            .poll_fd()
            .try_clone_to_owned()
            .map_err(connect_error)?;
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: the duplicate stays open and the same until the AsyncFd is dropped"
        )]
        let socket = AsyncFd::with_interest(poll, Interest::READABLE).map_err(connect_error)?;
        let (finished, reads) = mpsc::unbounded_channel();
        let (finished_captures, captures) = mpsc::unbounded_channel();
        let client = Client::new(globals, queue.handle(), finished, finished_captures);
        Ok(Self {
            conn,
            queue,
            client,
            socket,
            reads,
            captures,
        })
    }

    /// What the compositor advertises now: the registry is kept up to date as events are
    /// dispatched.
    pub(crate) fn support(&self) -> Support {
        Support::advertised(&self.client.globals)
    }

    /// Binds what `demand` has and the connection doesn't, and releases what the demand dropped;
    /// notes in `demand` the still requests it took up.
    pub(crate) fn apply(&mut self, demand: &mut Demand) {
        self.client.apply(demand);
    }

    /// Sends `command` to the compositor, if it is for a protocol bound. A workspace request
    /// leaves with the next [`flush`](Self::flush), together with the others since the last.
    pub(crate) fn command(&mut self, command: &Command) {
        self.client.command(command);
    }

    /// Whether no output change is staged or out.
    pub(crate) fn outputs_idle(&self) -> bool {
        self.client.outputs_idle()
    }

    /// Sends everything queued, a workspace commit included.
    ///
    /// # Errors
    ///
    /// When the connection is broken.
    pub(crate) fn flush(&mut self) -> Result<(), Error> {
        self.client.commit_workspaces();
        match self.conn.flush() {
            Ok(()) => Ok(()),
            // the socket's buffer is full; the rest goes with the next flush, and our traffic is a
            // few small requests, so it is not waited for
            Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(connection_error(error)),
        }
    }

    /// Reads what the compositor has sent into the queue, for a source that polls: `Pending`
    /// registers the waker with the socket. Handle it with [`dispatch`](Self::dispatch) and
    /// [`take_updates`](Self::take_updates).
    ///
    /// # Errors
    ///
    /// When the connection is broken or the compositor broke the protocol.
    pub(crate) fn poll_events(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        poll_read(&self.conn, &self.socket, cx)
    }

    /// Waits until the compositor has sent something, or a read or a capture task has ended, and
    /// takes it in, for a test that drives the connection by hand.
    #[cfg(test)]
    pub(crate) async fn wait(&mut self) -> Result<(), Error> {
        let Self {
            conn,
            socket,
            client,
            reads,
            captures,
            ..
        } = self;
        tokio::select! {
            read = std::future::poll_fn(|cx| poll_read(conn, socket, cx)) => read,
            Some(done) = reads.recv() => {
                client.read_done(done);
                Ok(())
            }
            Some(finished) = captures.recv() => {
                client.capture_finished(finished);
                Ok(())
            }
        }
    }

    /// Takes in a read of the selection that ended.
    pub(crate) fn read_done(&mut self, done: ReadDone) {
        self.client.read_done(done);
    }

    /// Takes in a capture task that ended.
    pub(crate) fn capture_finished(&mut self, finished: Finished) {
        self.client.capture_finished(finished);
    }

    /// Handles the events read so far.
    ///
    /// # Errors
    ///
    /// When the compositor broke the protocol.
    pub(crate) fn dispatch(&mut self) -> Result<(), Error> {
        self.queue
            .dispatch_pending(&mut self.client)
            .map(|_handled| ())
            .map_err(connection_error)?;
        self.client.pump_capture();
        Ok(())
    }

    /// When something timed runs out: the confirmation of an output change, a preview that is
    /// due, a capture the compositor doesn't answer.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let confirmation = self
            .client
            .management
            .as_ref()
            .and_then(|live| live.transaction.deadline());
        let capture = self
            .client
            .capture
            .as_ref()
            .and_then(capture::LiveCapture::deadline);
        [confirmation, capture].into_iter().flatten().min()
    }

    /// Takes back an output change whose confirmation ran out, and goes on with the captures.
    pub(crate) fn expire(&mut self) {
        let now = Instant::now();
        let send = self
            .client
            .management
            .as_mut()
            .and_then(|live| live.transaction.expire(now));
        self.client.run(send, false);
        self.client.expire_capture(now);
    }

    /// The states that changed since the last call.
    pub(crate) fn take_updates(&mut self) -> Updates {
        std::mem::take(&mut self.client.updates)
    }

    /// The calls that ended since the last call, for the service to end their attempts.
    pub(crate) fn take_ended(&mut self) -> Vec<crate::command::Ended> {
        std::mem::take(&mut self.client.ended)
    }
}

/// Reads what the compositor has sent into the queue: `Pending` registers the waker with the
/// socket.
fn poll_read(
    conn: &Connection,
    socket: &AsyncFd<OwnedFd>,
    cx: &mut Context<'_>,
) -> Poll<Result<(), Error>> {
    loop {
        let mut ready = match socket.poll_read_ready(cx) {
            Poll::Ready(Ok(ready)) => ready,
            Poll::Ready(Err(error)) => return Poll::Ready(Err(connection_error(error))),
            Poll::Pending => return Poll::Pending,
        };
        let read = ready.try_io(|fd| match conn.prepare_read() {
            // events are queued already: nothing to read until they are handled
            None => Ok(()),
            // libwayland's read reports a socket with nothing in it as success, so tokio would
            // keep the descriptor ready and this would return at once, forever: ask the
            // socket, and say WouldBlock when it is empty
            Some(guard) if !readable(fd.get_ref()) => {
                drop(guard);
                Err(io::ErrorKind::WouldBlock.into())
            }
            Some(guard) => match guard.read() {
                Ok(_) => Ok(()),
                Err(WaylandError::Io(error)) => Err(error),
                Err(error) => Err(io::Error::other(error)),
            },
        });
        match read {
            Ok(read) => return Poll::Ready(read.map_err(connection_error)),
            Err(_would_block) => {}
        }
    }
}

/// Whether the socket has something to read now.
fn readable(fd: &OwnedFd) -> bool {
    let mut polled = [rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)];
    let now = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // an error leaves it to the read, which reports it
    rustix::event::poll(&mut polled, Some(&now)).map_or(true, |ready| ready > 0)
}

fn connect_error(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Connect {
        source: Box::new(error),
    }
}

fn connection_error(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Connection {
        source: Box::new(error),
    }
}

/// How many events each protocol sent, by the names `atria msg stats` lists them under: a poll of
/// the connection dispatches every bound protocol's events at once, so only these tell which one
/// woke the service.
#[derive(Debug, Clone)]
struct Events {
    registry: EventCounter,
    outputs: EventCounter,
    toplevels: EventCounter,
    workspaces: EventCounter,
    idle: EventCounter,
    clipboard: EventCounter,
    capture: EventCounter,
    gamma: EventCounter,
    input_method: EventCounter,
    virtual_keys: EventCounter,
}

impl Events {
    fn new() -> Self {
        Self {
            registry: event_counter("registry"),
            outputs: event_counter("outputs"),
            toplevels: event_counter("toplevels"),
            workspaces: event_counter("workspaces"),
            idle: event_counter("idle"),
            clipboard: event_counter("clipboard"),
            capture: event_counter("capture"),
            gamma: event_counter("gamma"),
            input_method: event_counter("input-method"),
            virtual_keys: event_counter("virtual-keys"),
        }
    }
}

/// The dispatch state of the connection's event queue.
pub(crate) struct Client {
    events: Events,
    globals: GlobalList,
    qh: QueueHandle<Client>,
    outputs: HashMap<u32, Output>,
    seat: Option<WlSeat>,
    toplevels: Option<LiveToplevels>,
    workspaces: Option<LiveWorkspaces>,
    idle: Option<LiveIdle>,
    management: Option<LiveOutputs>,
    clipboard: Option<LiveClipboard>,
    capture: Option<capture::LiveCapture>,
    gamma: Option<gamma::LiveGamma>,
    input_method: Option<input_method::LiveInputMethod>,
    /// Whether the seat has a touch device.
    touch: bool,
    /// Whether the seat has a keyboard.
    seat_has_keyboard: bool,
    keys: virtual_keys::Keys,
    /// The policy, while a window wants the input method.
    input_method_wanted: Option<InputMethodPolicy>,
    finished_reads: mpsc::UnboundedSender<ReadDone>,
    finished_captures: mpsc::UnboundedSender<Finished>,
    /// The copy the latest `copy` asked for, which ends whether or not the still it came from
    /// is still there.
    copy_serial: u64,
    copies: tokio::task::JoinSet<()>,
    updates: Updates,
    /// The calls that ended since the service last took them.
    ended: Vec<crate::command::Ended>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("outputs", &self.outputs.len())
            .field("toplevels", &self.toplevels.is_some())
            .field("workspaces", &self.workspaces.is_some())
            .field("idle", &self.idle.is_some())
            .field("management", &self.management.is_some())
            .field("clipboard", &self.clipboard.is_some())
            .field("capture", &self.capture.is_some())
            .field("gamma", &self.gamma.is_some())
            .field("input_method", &self.input_method.is_some())
            .finish_non_exhaustive()
    }
}

impl Client {
    fn new(
        globals: GlobalList,
        qh: QueueHandle<Client>,
        finished_reads: mpsc::UnboundedSender<ReadDone>,
        finished_captures: mpsc::UnboundedSender<Finished>,
    ) -> Self {
        Self {
            events: Events::new(),
            globals,
            qh,
            outputs: HashMap::new(),
            seat: None,
            toplevels: None,
            workspaces: None,
            idle: None,
            management: None,
            clipboard: None,
            capture: None,
            gamma: None,
            input_method: None,
            touch: false,
            seat_has_keyboard: false,
            keys: virtual_keys::Keys::default(),
            input_method_wanted: None,
            finished_reads,
            finished_captures,
            copy_serial: 0,
            copies: tokio::task::JoinSet::new(),
            updates: Updates::default(),
            ended: Vec::new(),
        }
    }

    fn apply(&mut self, demand: &mut Demand) {
        let wants_capture = demand.wants_capture();
        let wants_outputs = demand.toplevels
            || demand.workspaces
            || demand.outputs
            || wants_capture
            || demand.wants_gamma();
        if wants_outputs {
            self.bind_outputs();
        }
        if demand.toplevels
            || !demand.idle.is_empty()
            || demand.clipboard
            || demand.clipboard_history.is_some()
            || demand.wants_input_method()
        {
            self.bind_seat();
        }
        match (demand.toplevels, self.toplevels.is_some()) {
            (true, false) => self.start_toplevels(),
            (false, true) => self.stop_toplevels(),
            _ => {}
        }
        match (demand.workspaces, self.workspaces.is_some()) {
            (true, false) => self.start_workspaces(),
            (false, true) => self.stop_workspaces(),
            _ => {}
        }
        match (demand.outputs, self.management.is_some()) {
            (true, false) => self.start_outputs(),
            (false, true) => self.release_outputs_demand(),
            (true, true) => {
                if let Some(live) = &mut self.management {
                    live.wanted = true;
                }
            }
            (false, false) => {}
        }
        self.watch_clipboard(
            demand.clipboard || demand.clipboard_history.is_some(),
            demand.clipboard_history,
        );
        self.watch_idle(&demand.idle);
        self.watch_capture(demand);
        self.watch_gamma(demand);
        self.watch_input_method(demand);
        if !wants_outputs {
            self.release_outputs();
        }
    }

    fn bind_seat(&mut self) {
        if self.seat.is_none() {
            self.seat = self.globals.bind(&self.qh, 1..=1, ()).ok();
        }
    }

    fn command(&mut self, command: &Command) {
        match command {
            Command::Activate(id) => self.control(id, ZwlrForeignToplevelHandleV1::activate),
            Command::Close(id) => self.control(id, |handle, _seat| handle.close()),
            Command::SetMinimized { id, minimized } => {
                let minimized = *minimized;
                self.control(id, move |handle, _seat| {
                    if minimized {
                        handle.set_minimized();
                    } else {
                        handle.unset_minimized();
                    }
                });
            }
            Command::ActivateWorkspace(id) => self.activate_workspace(id),
            Command::SetOutput { .. }
            | Command::TestOutputs
            | Command::ApplyOutputs { .. }
            | Command::ConfirmOutputs
            | Command::RevertOutputs
            | Command::DiscardOutputs => self.output_command(command),
            Command::SetClipboardText(_)
            | Command::CopyEntry(_)
            | Command::PinEntry { .. }
            | Command::RemoveEntry(_)
            | Command::ClearHistory => self.clipboard_command(command),
            Command::SaveStill { .. } | Command::CopyStill { .. } | Command::DiscardStill => {
                self.capture_command(command);
            }
            Command::CommitText(_) | Command::DeleteSurrounding { .. } => {
                self.input_method_command(command);
            }
            Command::PressKey(_) | Command::ReleaseKey(_) => self.key_command(command),
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.registry.count();
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                let wants_outputs = state.toplevels.is_some()
                    || state.workspaces.is_some()
                    || state.management.is_some()
                    || state.capture.is_some()
                    || state.gamma.is_some();
                if wants_outputs && interface == WlOutput::interface().name {
                    state.bind_output(registry, name, version);
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(output) = state.outputs.remove(&name) {
                    output.release();
                    state.refresh_toplevels();
                    state.refresh_workspaces();
                    state.refresh_management();
                    state.drop_gamma_output(name);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for Client {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.registry.count();
        if let wl_seat::Event::Capabilities { capabilities } = event {
            let capabilities = capabilities
                .into_result()
                .unwrap_or(wl_seat::Capability::empty());
            state.seat_has_keyboard = capabilities.contains(wl_seat::Capability::Keyboard);
            let touch = capabilities.contains(wl_seat::Capability::Touch);
            if touch != state.touch {
                state.touch = touch;
                state.touch_changed();
            }
        }
    }
}
