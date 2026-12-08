//! A fake compositor for the protocols service's tests: a `wayland-server` display on a socket in a
//! temp dir, on a thread of its own, that speaks whatever protocols the test file implements for
//! [`Base`]. A test reaches into it with [`Fake::call`], which runs a closure on the compositor's
//! thread (where the resources live and events are sent) and returns what it gives back. Shared by
//! `gamma_fake.rs`, `compositor_fake.rs` and `data_control_fake.rs`.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]
#![allow(dead_code, reason = "each test file uses its part")]

use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use std::fmt::Debug;

use atria_compositor::{CompositorState, CompositorView};
use atria_core::actor::{ActionType, Demand, DemandOf, SnapshotOf};
use atria_core::definition::{AnyQuery, AttemptKey, AttemptValue, Callback, Length, Wants};
use atria_core::runtime::Mailbox;
use atria_protocols::view::capture::{
    self, CaptureKind, CaptureTargetRef, CaptureView, Preview, PreviewEvery,
};
use atria_protocols::view::clipboard::{self, ClipboardHistory, ClipboardView};
use atria_protocols::view::gamma::{self, GammaLease, GammaView};
use atria_protocols::view::outputs::{self, OutputsView};
use atria_protocols::{
    CaptureState, CaptureTarget, ClipboardState, EntryId, GammaState, InputMethodPolicy,
    InputMethodState, OutputChange, OutputId, OutputsState, Protocols, ProtocolsConfig,
    ProtocolsState, Region, Text, Tint, ToplevelId, ToplevelsState, WorkspaceId, WorkspacesState,
};
use atria_test_support::{Caller, Running};
use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd, poll};
use tokio::sync::watch;
use tokio::time::timeout;
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol::wl_output::{self, WlOutput};
use wayland_server::protocol::wl_seat::{self, WlSeat};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, ListeningSocket, New, Resource,
};

pub(crate) const PATIENCE: Duration = Duration::from_secs(10);

/// The name a `wl_output` global tells its clients.
#[derive(Debug, Clone)]
pub(crate) struct OutputName(pub String);

/// The state of the fake's display: the test file's own state, `inner`, and the outputs bound.
pub(crate) struct Base<T> {
    pub(crate) inner: T,
    /// Every `wl_output` a client bound, by name.
    pub(crate) outputs: Vec<(String, WlOutput)>,
    /// Every `wl_seat` a client bound.
    pub(crate) seats: Vec<WlSeat>,
}

impl<T> Base<T> {
    /// The bound `wl_output` called `name` that belongs to the client of `like`.
    pub(crate) fn output_of(&self, name: &str, like: &impl Resource) -> Option<WlOutput> {
        let client = like.client()?.id();
        self.outputs
            .iter()
            .find(|(held, output)| {
                held == name
                    && output.is_alive()
                    && output.client().is_some_and(|owner| owner.id() == client)
            })
            .map(|(_, output)| output.clone())
    }
}

struct Nobody;

impl ClientData for Nobody {
    fn initialized(&self, _client: ClientId) {}
    fn disconnected(&self, _client: ClientId, _reason: DisconnectReason) {}
}

impl<T: 'static> GlobalDispatch<WlOutput, OutputName> for Base<T> {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WlOutput>,
        name: &OutputName,
        init: &mut DataInit<'_, Self>,
    ) {
        let output = init.init(resource, name.clone());
        output.name(name.0.clone());
        output.done();
        state.outputs.push((name.0.clone(), output));
    }
}

impl<T: 'static> Dispatch<WlOutput, OutputName> for Base<T> {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _output: &WlOutput,
        _request: wl_output::Request,
        _name: &OutputName,
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl<T: 'static> GlobalDispatch<WlSeat, ()> for Base<T> {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WlSeat>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let seat = init.init(resource, ());
        seat.capabilities(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer);
        state.seats.push(seat);
    }
}

impl<T: 'static> Dispatch<WlSeat, ()> for Base<T> {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _seat: &WlSeat,
        _request: wl_seat::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
    }
}

/// A closure for the compositor's thread.
type Task<T> = Box<dyn FnOnce(&mut Base<T>, &mut DisplayHandle) + Send>;

struct Shared<T> {
    tasks: Mutex<VecDeque<Task<T>>>,
    stop: AtomicBool,
    wake: OwnedFd,
}

impl<T> Shared<T> {
    fn wake(&self) {
        // a full counter or a failed write only means the thread is awake or going away
        rustix::io::write(&self.wake, &1_u64.to_ne_bytes()).unwrap_or_default();
    }
}

/// The compositor, on a thread of its own.
pub(crate) struct Fake<T: Send + 'static> {
    shared: Arc<Shared<T>>,
    thread: Option<JoinHandle<()>>,
    pub(crate) socket: PathBuf,
}

impl<T: Send + 'static> Fake<T> {
    /// Starts a compositor listening on `dir/name` with `inner`; `setup` makes the first globals.
    pub(crate) fn start(
        dir: &Path,
        name: &str,
        inner: T,
        setup: impl FnOnce(&mut Base<T>, &mut DisplayHandle),
    ) -> Self {
        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).expect("an eventfd");
        let shared = Arc::new(Shared {
            tasks: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
            wake,
        });
        let socket = dir.join(name);
        let listener = ListeningSocket::bind_absolute(socket.clone()).expect("a socket");
        let mut display = wayland_server::Display::<Base<T>>::new().expect("a display");
        let mut handle = display.handle();
        let mut state = Base {
            inner,
            outputs: Vec::new(),
            seats: Vec::new(),
        };
        setup(&mut state, &mut handle);
        let thread = std::thread::spawn({
            let shared = Arc::clone(&shared);
            move || {
                while !shared.stop.load(Ordering::Relaxed) {
                    while let Some(stream) = listener.accept().expect("accepting") {
                        handle
                            .insert_client(stream, Arc::new(Nobody))
                            .expect("a client");
                    }
                    let tasks: Vec<Task<T>> = shared.tasks.lock().unwrap().drain(..).collect();
                    for task in tasks {
                        task(&mut state, &mut handle);
                    }
                    display.dispatch_clients(&mut state).expect("dispatching");
                    display.flush_clients().expect("flushing");
                    let backend = display.backend();
                    let fds = backend.poll_fd();
                    let mut polled = [
                        PollFd::new(&fds, PollFlags::IN),
                        PollFd::new(&listener, PollFlags::IN),
                        PollFd::new(&shared.wake, PollFlags::IN),
                    ];
                    // the tick only bounds how long a stop request can go unseen
                    let tick = rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 100_000_000,
                    };
                    poll(&mut polled, Some(&tick)).expect("polling");
                    let mut counter = [0_u8; 8];
                    rustix::io::read(&shared.wake, &mut counter).unwrap_or_default();
                }
            }
        });
        Self {
            shared,
            thread: Some(thread),
            socket,
        }
    }

    /// Runs `task` on the compositor's thread, where it may send events, and returns its result.
    /// Everything it sent is flushed to the clients before the next time the thread waits.
    pub(crate) fn call<R: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Base<T>, &mut DisplayHandle) -> R + Send + 'static,
    ) -> R {
        let (reply, answer) = mpsc::channel();
        self.shared
            .tasks
            .lock()
            .unwrap()
            .push_back(Box::new(move |state, handle| {
                reply.send(task(state, handle)).unwrap_or_default();
            }));
        self.shared.wake();
        answer
            .recv_timeout(PATIENCE)
            .expect("the compositor ran it")
    }

    /// Polls `read` until `check` passes.
    pub(crate) async fn until<R: Send + Debug + 'static>(
        &self,
        read: impl Fn(&mut Base<T>) -> R + Clone + Send + 'static,
        check: impl Fn(&R) -> bool,
    ) -> R {
        timeout(PATIENCE, async {
            loop {
                let seen = self.call({
                    let read = read.clone();
                    move |state, _| read(state)
                });
                if check(&seen) {
                    return seen;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the compositor never saw it"))
    }
}

impl<T: Send + 'static> Drop for Fake<T> {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake();
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap_or_default();
        }
    }
}

/// What a test asks of the service, as the windows would: the demand it places (reads, asks and
/// elements) and the actions it sends.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Command {
    WantToplevels(bool),
    /// `Compositor.workspaces` read, or not.
    WantWorkspaces(bool),
    /// `Compositor.windows` read, or not.
    WantCompositorWindows(bool),
    WantOutputs(bool),
    WantClipboard(bool),
    WantClipboardHistory(bool),
    /// The most bytes of unpinned text the history placed keeps.
    SetHistoryQuota(u32),
    WantStill(bool),
    WantGamma(bool),
    /// A `GammaLease` placed with this tint, or removed.
    LeaseGamma(Option<Tint>),
    /// A preview asked for, once.
    WantPreviews(Vec<CaptureTarget>),
    /// The box, in logical pixels, the previews asked for from now on fit.
    SetPreviewSize {
        width: u32,
        height: u32,
    },
    /// Previews asked for that are taken again this often, or once.
    WantPreviewInterval(Option<Duration>),
    CaptureStill(CaptureTarget),
    DiscardStill,
    SaveStill {
        path: PathBuf,
        region: Option<Region>,
    },
    CopyStill {
        region: Option<Region>,
    },
    SetClipboardText(Text),
    CopyEntry(EntryId),
    PinEntry {
        id: EntryId,
        pinned: bool,
    },
    RemoveEntry(EntryId),
    ClearHistory,
    Activate(ToplevelId),
    Close(ToplevelId),
    SetMinimized {
        id: ToplevelId,
        minimized: bool,
    },
    ActivateWorkspace(WorkspaceId),
    /// The `Compositor` actions, by the window's or the workspace's id.
    CompositorSetFullscreen {
        id: String,
        fullscreen: bool,
    },
    CompositorMoveToWorkspace {
        window: String,
        workspace: String,
    },
    SetOutput {
        id: OutputId,
        change: OutputChange,
    },
    TestOutputs,
    ApplyOutputs {
        confirm_within: Duration,
    },
    ConfirmOutputs,
    RevertOutputs,
    DiscardOutputs,
    SetGamma {
        target: GammaTarget,
        tint: Tint,
    },
    ResetGamma(GammaTarget),
}

/// Which outputs a gamma action is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GammaTarget {
    All,
    Output(OutputId),
}

/// What the windows of a test want, kept between commands: the last word on each counts.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one word for each global a test wants read"
)]
struct Wanting {
    toplevels: bool,
    workspaces: bool,
    compositor_windows: bool,
    outputs: bool,
    clipboard: bool,
    history: bool,
    history_quota: Option<u32>,
    still: bool,
    gamma: bool,
    lease: Option<Tint>,
    previews: Vec<CaptureTarget>,
    preview_size: Option<(u32, u32)>,
    preview_interval: Option<Duration>,
}

impl Wanting {
    fn demand(&self) -> DemandOf<Protocols> {
        let mut wants = Wants::default();
        for (wanted, property) in [
            (self.toplevels, CaptureView::WINDOWS),
            (self.workspaces, CompositorView::WORKSPACES),
            (self.compositor_windows, CompositorView::WINDOWS),
            (self.outputs, OutputsView::OUTPUTS),
            (self.clipboard, ClipboardView::SELECTION),
            (self.gamma, GammaView::OUTPUTS),
        ] {
            if wanted {
                wants = wants.read(property, None);
            }
        }
        if self.history {
            wants = wants.place(match self.history_quota {
                Some(quota) => ClipboardHistory {
                    quota: f64::from(quota),
                },
                None => ClipboardHistory::default(),
            });
        }
        if let Some(tint) = self.lease {
            wants = wants.place(GammaLease {
                temperature: i32::try_from(tint.temperature).unwrap_or(6500),
                brightness: tint.brightness,
            });
        }
        let mut queries: Vec<AnyQuery> = Vec::new();
        if self.still {
            queries.push(AnyQuery::new(still_ask()));
        }
        let (width, height) = self.preview_size.unwrap_or((320, 180));
        let (width, height) = (Length(f64::from(width)), Length(f64::from(height)));
        queries.extend(
            self.previews
                .iter()
                .map(|target| match self.preview_interval {
                    Some(interval) => AnyQuery::new(PreviewEvery {
                        target: target_ref(target),
                        width,
                        height,
                        interval,
                        window_scale: 1.0,
                    }),
                    None => AnyQuery::new(Preview {
                        target: target_ref(target),
                        width,
                        height,
                        window_scale: 1.0,
                    }),
                }),
        );
        Demand { wants, queries }
    }
}

/// The name the still of every test is kept under.
pub(crate) const STILL: &str = "shot";

/// The ask `WantStill` makes.
pub(crate) fn still_ask() -> capture::Still {
    capture::Still { name: STILL.into() }
}

/// The picture of the still `WantStill` asks for: `None` until it exists and after it is gone.
pub(crate) fn still_in(snapshot: &SnapshotOf<Protocols>) -> Option<&atria_core::Pixels> {
    snapshot.answer_of(&still_ask())?.0.as_ref()
}

pub(crate) fn target_ref(target: &CaptureTarget) -> CaptureTargetRef {
    match target {
        CaptureTarget::Output(output) => CaptureTargetRef {
            kind: CaptureKind::Output,
            id: output.0.clone(),
        },
        CaptureTarget::Toplevel(window) => CaptureTargetRef {
            kind: CaptureKind::Toplevel,
            id: window.0.clone(),
        },
    }
}

/// Where a test sends its commands: wishes become the demand, the rest actions.
pub(crate) struct Commands {
    mailbox: Mailbox<Protocols>,
    caller: Caller<Protocols>,
    wanting: Mutex<Wanting>,
}

impl Commands {
    /// The commands of a service that is started by hand, one that never gets available.
    /// Calls `action` as a window does.
    fn call<A: Callback + ActionType>(&self, action: A) {
        self.caller.call(action);
    }

    pub(crate) fn new(running: &Running<Protocols>) -> Self {
        Self {
            mailbox: running.mailbox.clone(),
            caller: running.caller(),
            wanting: Mutex::new(Wanting::default()),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm for each command, most of them one action"
    )]
    pub(crate) fn send(&self, command: Command) {
        let mut wanting = self.wanting.lock().expect("the wants");
        let mailbox = &self.mailbox;
        match command {
            Command::WantToplevels(on) => wanting.toplevels = on,
            Command::WantWorkspaces(on) => wanting.workspaces = on,
            Command::WantCompositorWindows(on) => wanting.compositor_windows = on,
            Command::WantOutputs(on) => wanting.outputs = on,
            Command::WantClipboard(on) => wanting.clipboard = on,
            Command::WantClipboardHistory(on) => wanting.history = on,
            Command::SetHistoryQuota(quota) => wanting.history_quota = Some(quota),
            Command::WantStill(on) => wanting.still = on,
            Command::WantGamma(on) => wanting.gamma = on,
            Command::LeaseGamma(tint) => wanting.lease = tint,
            Command::WantPreviews(targets) => wanting.previews = targets,
            Command::SetPreviewSize { width, height } => {
                wanting.preview_size = Some((width, height));
            }
            Command::WantPreviewInterval(interval) => wanting.preview_interval = interval,
            Command::CaptureStill(target) => self.call(capture::Capture {
                name: STILL.into(),
                target: target_ref(&target),
            }),
            Command::DiscardStill => mailbox.act(capture::Discard { name: STILL.into() }),
            Command::SaveStill { path, region } => {
                let path = path.display().to_string();
                match region {
                    Some(region) => {
                        self.call(capture::SaveRegion {
                            name: STILL.into(),
                            path,
                            region,
                        });
                    }
                    None => self.call(capture::Save {
                        name: STILL.into(),
                        path,
                    }),
                }
            }
            Command::CopyStill { region } => match region {
                Some(region) => self.call(capture::CopyRegion {
                    name: STILL.into(),
                    region,
                }),
                None => self.call(capture::Copy { name: STILL.into() }),
            },
            Command::SetClipboardText(text) => mailbox.act(clipboard::SetText { text }),
            Command::CopyEntry(entry_id) => mailbox.act(clipboard::Copy { entry_id }),
            Command::PinEntry { id, pinned } => mailbox.act(clipboard::SetPinned {
                entry_id: id,
                pinned,
            }),
            Command::RemoveEntry(entry_id) => mailbox.act(clipboard::Remove { entry_id }),
            Command::ClearHistory => mailbox.act(clipboard::ClearHistory),
            Command::Activate(id) => mailbox.act(atria_compositor::Activate { window_id: id.0 }),
            Command::Close(id) => mailbox.act(atria_compositor::Close { window_id: id.0 }),
            Command::SetMinimized { id, minimized } => {
                mailbox.act(atria_compositor::SetMinimized {
                    window_id: id.0,
                    minimized,
                });
            }
            Command::ActivateWorkspace(workspace_id) => {
                mailbox.act(atria_compositor::ActivateWorkspace {
                    workspace_id: workspace_id.0,
                });
            }
            Command::CompositorSetFullscreen { id, fullscreen } => {
                mailbox.act(atria_compositor::SetFullscreen {
                    window_id: id,
                    fullscreen,
                });
            }
            Command::CompositorMoveToWorkspace { window, workspace } => {
                mailbox.act(atria_compositor::MoveToWorkspace {
                    window_id: window,
                    workspace_id: workspace,
                });
            }
            Command::SetOutput { id, change } => match change {
                OutputChange::Enabled(enabled) => mailbox.act(outputs::SetEnabled {
                    output_id: id,
                    enabled,
                }),
                OutputChange::Mode(mode_id) => mailbox.act(outputs::SetMode {
                    output_id: id,
                    mode_id,
                }),
                OutputChange::Scale(scale) => mailbox.act(outputs::SetScale {
                    output_id: id,
                    scale,
                }),
                OutputChange::Transform(transform) => mailbox.act(outputs::SetTransform {
                    output_id: id,
                    transform,
                }),
                OutputChange::Position { x, y } => mailbox.act(outputs::SetPosition {
                    output_id: id,
                    x: x.into(),
                    y: y.into(),
                }),
                OutputChange::AdaptiveSync(enabled) => mailbox.act(outputs::SetAdaptiveSync {
                    output_id: id,
                    enabled,
                }),
            },
            Command::TestOutputs => self.call(outputs::Test),
            Command::ApplyOutputs { confirm_within } => {
                self.call(outputs::Apply { confirm_within });
            }
            Command::ConfirmOutputs => mailbox.act(outputs::Confirm),
            Command::RevertOutputs => mailbox.act(outputs::Revert),
            Command::DiscardOutputs => mailbox.act(outputs::Discard),
            Command::SetGamma { target, tint } => {
                let (temperature, brightness) = (
                    i32::try_from(tint.temperature).unwrap_or(6500),
                    tint.brightness,
                );
                match target {
                    GammaTarget::All => mailbox.act(gamma::SetAll {
                        temperature,
                        brightness,
                    }),
                    GammaTarget::Output(output_id) => mailbox.act(gamma::Set {
                        output_id,
                        temperature,
                        brightness,
                    }),
                }
            }
            Command::ResetGamma(target) => match target {
                GammaTarget::All => mailbox.act(gamma::ResetAll),
                GammaTarget::Output(output_id) => mailbox.act(gamma::Reset { output_id }),
            },
        }
        // the actions above are sent already; the demand is one value, all of it each time
        mailbox.demand(wanting.demand());
    }
}

/// One global's part of the state the service publishes.
pub(crate) struct Part<T: 'static> {
    snapshot: watch::Receiver<SnapshotOf<Protocols>>,
    get: fn(&ProtocolsState) -> &Arc<T>,
}

impl<T: Clone + Debug + 'static> Part<T> {
    /// The part as it is now.
    pub(crate) fn get(&self) -> T {
        let snapshot = self.snapshot.borrow().clone();
        (**(self.get)(&snapshot.value)).clone()
    }
}

/// Waits until the part passes `check` and returns it; fails the test after [`PATIENCE`].
pub(crate) async fn until<T: Clone + Debug + 'static>(
    part: &mut Part<T>,
    check: impl Fn(&T) -> bool,
) -> T {
    timeout(PATIENCE, async {
        loop {
            let value = part.get();
            if check(&value) {
                return value;
            }
            part.snapshot
                .changed()
                .await
                .expect("the service is running");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the state never matched: {:#?}", part.get()))
}

/// The parts of the state, each as the old per-global states were.
pub(crate) struct States {
    pub(crate) toplevels: Part<ToplevelsState>,
    pub(crate) workspaces: Part<WorkspacesState>,
    pub(crate) compositor: Part<CompositorState>,
    pub(crate) outputs: Part<OutputsState>,
    pub(crate) clipboard: Part<ClipboardState>,
    pub(crate) capture: Part<CaptureState>,
    pub(crate) gamma: Part<GammaState>,
    pub(crate) input_method: Part<InputMethodState>,
}

/// The running service, with the states it publishes and where its commands go.
pub(crate) struct Started {
    running: Running<Protocols>,
    pub(crate) states: States,
    pub(crate) commands: Commands,
}

impl Started {
    /// Waits until the still `WantStill` asks for passes `check`, which is given its picture.
    pub(crate) async fn until_still(
        &mut self,
        check: impl Fn(Option<&atria_core::Pixels>) -> bool,
    ) -> Option<atria_core::Pixels> {
        let snapshot = atria_test_support::until(&mut self.running.snapshot, |snapshot| {
            check(still_in(snapshot))
        })
        .await;
        still_in(&snapshot).cloned()
    }

    pub(crate) async fn shutdown(self) {
        self.running.shutdown().await;
    }

    /// The latest attempt of the action `A` of `global` (one without a target), once it ended.
    pub(crate) async fn ended<A: Callback>(&self, global: &'static str) -> AttemptValue {
        self.running.attempt_ended(&key::<A>(global)).await
    }
}

/// The key of the attempt of the action `A`, which has no target.
pub(crate) fn key<A: Callback>(global: &'static str) -> AttemptKey {
    AttemptKey::of(global, A::NAME, &[], &[])
}

impl Deref for Started {
    type Target = Running<Protocols>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl DerefMut for Started {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

/// Starts the service on the compositor at `socket` and waits until it is available.
pub(crate) async fn start(socket: &Path) -> Started {
    let mut running = Running::<Protocols>::start(ProtocolsConfig::new(
        socket.to_owned(),
        InputMethodPolicy::Off,
    ));
    running.until_available().await;
    let states = States {
        toplevels: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.toplevels,
        },
        workspaces: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.workspaces,
        },
        compositor: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.compositor,
        },
        outputs: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.outputs,
        },
        clipboard: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.clipboard,
        },
        capture: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.capture,
        },
        gamma: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.gamma,
        },
        input_method: Part {
            snapshot: running.snapshot.clone(),
            get: |state| &state.input_method,
        },
    };
    let commands = Commands::new(&running);
    Started {
        running,
        states,
        commands,
    }
}

/// Creates a resource of `parent`'s client and version, to be announced by an event of `parent`.
pub(crate) fn child<I, U, D>(handle: &DisplayHandle, parent: &impl Resource, data: U) -> I
where
    I: Resource + 'static,
    U: Send + Sync + 'static,
    D: Dispatch<I, U> + 'static,
{
    handle
        .get_client(parent.id())
        .expect("the parent's client")
        .create_resource::<I, U, D>(handle, parent.version(), data)
        .expect("a resource")
}
