//! The [`Sway`] service: sway's IPC over one connection for requests and one for events, the
//! commands as actions, and the bindings meant for the shell.
//!
//! **What it follows:** the workspaces, outputs, mode and inputs always, and the window history
//! from the focus events, which reads nothing. The tree, which the windows and the scratchpad
//! are made of, is read and followed only while a window reads one of them.
//!
//! **What holds the actor up:** reading a stale reply again (a few requests over sway's socket)
//! and a command; events and actions wait for them. Both end the run when sway goes.

use std::path::PathBuf;
use std::sync::Arc;

use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, CompositorView, FrontOf, MoveToWorkspace, SetFloating,
    SetFullscreen, SetKeyboardLayout, SetMinimized, WindowsOf,
};
use atria_core::actor::{Ctx, Needs, RetryWhen, Service, Surface, Work};
use atria_core::ui::Ui;
use tokio::sync::OnceCell;
use tracing::{debug, warn};

use crate::history::{self, History};
use crate::ipc::{Connection, Frame};
use crate::reply::{self, Event, InputReply, Node, OutputReply, WindowChange, WorkspaceReply};
use crate::state::{self, Snapshot, WindowId};
use crate::view::{Refresh, Run, SwayState, SwayView, ZonesApplied, view};
use crate::{Error, compositor};

/// The events the service follows. `shutdown` ends a run: the socket goes away with sway.
const EVENTS: &str = r#"["window","workspace","output","mode","binding","input","shutdown"]"#;

/// The environment variable that names sway's socket.
const SOCKET: &str = "SWAYSOCK";

/// The most events one handler takes before it reads and publishes.
const BATCH: usize = 64;

/// Where a binding's words for the shell go: what follows `nop atria` in a `bindsym`.
type Bindings = Arc<dyn Fn(&str) + Send + Sync>;

/// Where the service finds its backends, kept across restarts.
#[derive(Clone)]
pub struct SwayConfig {
    socket: Option<PathBuf>,
    bindings: Bindings,
    /// Read off the services runtime by the first run, then shared by the later ones.
    registry: Arc<OnceCell<Arc<Registry>>>,
}

impl std::fmt::Debug for SwayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwayConfig")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

impl SwayConfig {
    /// The machine's own: the socket `$SWAYSOCK` names when sway answers on it, none where it
    /// isn't set or is empty, or nothing listens (a user manager that outlives a sway session
    /// keeps the variable); the service is then unavailable, not configured, and the protocols
    /// serve `Compositor`. `bindsym Mod4+Tab nop atria call
    /// switcher-next` sends `call switcher-next` to the runtime's requests through `ui`, in the
    /// order the bindings were pressed, without starting a process; sway does nothing for `nop`.
    /// Other bindings aren't sent.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        let socket = std::env::var_os(SOCKET)
            .filter(|socket| !socket.is_empty())
            .map(PathBuf::from)
            .filter(|socket| crate::ipc::is_live(socket));
        Self::new(socket, move |line| ui.request(line))
    }

    /// For sway's socket at `socket`, with `bindings` called for each binding line: for a shell
    /// that starts sway itself and for tests, which never reach the user's sway. Without a socket
    /// the service is unavailable, not configured.
    #[must_use]
    pub fn new(socket: Option<PathBuf>, bindings: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self {
            socket,
            bindings: Arc::new(bindings),
            registry: Arc::default(),
        }
    }

    /// Whether the session is sway's: there is a socket.
    #[must_use]
    pub fn in_session(&self) -> bool {
        self.socket.is_some()
    }

    /// Names the keyboard layouts through `registry` instead of the one installed on the machine.
    #[must_use]
    pub fn with_xkb_registry(mut self, registry: Registry) -> Self {
        self.registry = Arc::new(OnceCell::new_with(Some(Arc::new(registry))));
        self
    }
}

/// The sway service. A run connects to sway's socket, subscribes to its events, reads the
/// workspaces, outputs, binding mode and inputs, and publishes the state of the `Sway` and the
/// `Compositor` global from them; the tree is followed while a window reads the windows or the
/// scratchpad. Then it reads again what each event made stale and runs the commands. Fails with:
///
/// - [`Error::NotConfigured`] without a socket: unavailable for good;
/// - [`Error::Connect`] when the socket is missing and [`Error::Shutdown`] when sway announces its
///   exit: unavailable until the socket is created again, retried after a backoff when its
///   directory is missing;
/// - every other error, such as a socket that refuses connections or has a full backlog, a
///   broken connection, or a reply that doesn't parse: a restart after a backoff.
///
/// A command sway refuses is logged; it doesn't end the run.
pub struct Sway {
    bindings: Bindings,
    requests: Connection,
    events: Connection,
    replies: Replies,
    history: History,
    registry: Arc<Registry>,
    /// Whether the tree is read and followed: a window reads the windows or the scratchpad.
    followed: bool,
}

impl std::fmt::Debug for Sway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sway").finish_non_exhaustive()
    }
}

impl Service for Sway {
    const NAME: &'static str = "sway";
    type Config = SwayConfig;
    type State = SwayState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<SwayView>()
            .action(Self::run)
            .action(Self::refresh);
        surface
            .global::<CompositorView>()
            .action(Self::activate)
            .action(Self::close)
            .action(Self::activate_workspace)
            .action(Self::move_to_workspace)
            .action(Self::set_floating)
            .action(Self::set_fullscreen)
            .action(Self::set_minimized)
            .action(Self::set_keyboard_layout)
            .function::<WindowsOf, _>()
            .function::<FrontOf, _>();
        surface.internal(Self::zones_applied);
    }

    async fn start(config: &SwayConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let socket = config.socket.as_deref().ok_or(Error::NotConfigured)?;
        let registry = Registry::shared(&config.registry).await;
        let mut requests = Connection::connect(socket).await?;
        let mut events = Connection::connect(socket).await?;
        // before the first read, so a change in between isn't missed
        events.subscribe(EVENTS).await?;
        let replies = Replies::read(&mut requests).await?;
        let sway = Self {
            bindings: Arc::clone(&config.bindings),
            requests,
            events,
            replies,
            history: History::default(),
            registry,
            followed: false,
        };
        sway.publish(ctx);
        Ok(sway)
    }

    /// The events, always: the focused output and the bindings are the runtime's whatever a
    /// window reads. The tree is read once when a window reads the windows or the scratchpad, or
    /// calls `windows-of` or `front-of`, and followed while one does.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("events", |sway| &mut sway.events, Self::event);
        if needs.reads(CompositorView::WINDOWS) || needs.reads(SwayView::SCRATCHPAD) {
            work.hold("windows", Self::follow_windows, Self::unfollow_windows);
        }
        work
    }

    /// A missing directory is no reason to give up: it is retried after a backoff, as a refused
    /// connection is.
    fn retry_when(config: &SwayConfig, _cause: &Error) -> RetryWhen {
        match &config.socket {
            Some(socket) => {
                let socket = socket.clone();
                RetryWhen::from_future(async move { atria_core::wait_for_socket(&socket).await })
            }
            // `SWAYSOCK` doesn't change under a running shell
            None => RetryWhen::never(),
        }
    }
}

impl Sway {
    /// Runs a sway command as written, as `swaymsg` would. Such commands (`layout tabbed`, a
    /// resize, gaps) change the tree without an event, so it is read again.
    async fn run(&mut self, Run { command }: Run, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.execute(&command).await?;
        self.read_again(Stale::TREE, ctx).await
    }

    async fn refresh(&mut self, _: Refresh, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.read_again(Stale::LAYOUT, ctx).await
    }

    async fn zones_applied(&mut self, _: ZonesApplied, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.read_again(Stale::LAYOUT, ctx).await
    }

    async fn activate(&mut self, action: Activate) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn close(&mut self, action: Close) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn activate_workspace(&mut self, action: ActivateWorkspace) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn move_to_workspace(&mut self, action: MoveToWorkspace) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn set_floating(&mut self, action: SetFloating) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn set_fullscreen(&mut self, action: SetFullscreen) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn set_minimized(&mut self, action: SetMinimized) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    async fn set_keyboard_layout(&mut self, action: SetKeyboardLayout) -> Result<(), Error> {
        self.compositor_command(action.into()).await
    }

    /// A window reads the windows: the tree is read, and followed from now on.
    async fn follow_windows(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.replies.tree = self.requests.tree().await?;
        self.history.fill(&self.replies.tree);
        self.followed = true;
        self.publish(ctx);
        Ok(())
    }

    /// No window reads them any more, or the run ends: the tree is dropped, and the next publish
    /// leaves the windows out. The state stays as it is, as it does when a run fails.
    fn unfollow_windows(&mut self, _ctx: &mut Ctx<Self>) {
        self.followed = false;
        self.replies.tree = Node::default();
    }

    fn publish(&self, ctx: &mut Ctx<Self>) {
        let snapshot = self.replies.snapshot(&self.history);
        ctx.publish(SwayState {
            compositor: compositor::project(&snapshot, &self.replies.inputs, &self.registry),
            sway: view(&snapshot, &self.replies.outputs, &self.replies.mode),
        });
    }

    async fn read_again(&mut self, stale: Stale, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let stale = stale.following(self.followed);
        self.replies.read_again(&mut self.requests, stale).await?;
        self.publish(ctx);
        Ok(())
    }

    /// An event, and the burst that arrived with it: one read for all of it, up to a batch.
    async fn event(
        &mut self,
        frame: Result<Frame, Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let mut after = After::default();
        let mut stale = self.follow(&frame?, &mut after)?;
        let mut taken = 1;
        while taken < BATCH
            && let Some(frame) = self.events.buffered_frame()?
        {
            taken += 1;
            stale = stale.and(self.follow(&frame, &mut after)?);
        }
        if stale.following(self.followed) != Stale::NOTHING {
            self.read_again(stale, ctx).await?;
        }
        if after.closed {
            self.refocus_after_unread_close().await?;
        }
        if let Some((window, workspace)) = after.refocus
            && history::focus_is_lost(&self.replies.tree)
            && self
                .replies
                .workspaces
                .iter()
                .any(|known| known.focused && known.name == workspace)
        {
            // a window that is gone meanwhile makes sway refuse, which is fine
            debug!(window = window.0, "focusing the next window after a close");
            self.requests
                .run_command(&format!("[con_id={}] focus", window.0))
                .await?;
        }
        Ok(())
    }

    /// A window closed while the tree isn't followed: the one tree read of this event, which
    /// tells whether the focus is lost, and the most recent window of the focused workspace
    /// takes it.
    async fn refocus_after_unread_close(&mut self) -> Result<(), Error> {
        let tree = self.requests.tree().await?;
        self.history.fill(&tree);
        if let Some(workspace) = self.replies.workspaces.iter().find(|known| known.focused)
            && history::focus_is_lost(&tree)
            && let Some(window) = self.history.latest_on(&tree, &workspace.name)
        {
            debug!(window = window.0, "focusing the next window after a close");
            self.requests
                .run_command(&format!("[con_id={}] focus", window.0))
                .await?;
        }
        Ok(())
    }

    /// Applies one event to the history and the bindings, and says what must be read again.
    fn follow(&mut self, frame: &Frame, after: &mut After) -> Result<Stale, Error> {
        let Some(kind) = frame.event() else {
            debug!(
                kind = frame.kind,
                "a reply on the event connection, ignored"
            );
            return Ok(Stale::NOTHING);
        };
        let Some(event) = reply::event(kind, &frame.payload)? else {
            return Ok(Stale::NOTHING);
        };
        debug!(?event, "event");
        Ok(match event {
            Event::Workspace | Event::Output => Stale::LAYOUT,
            Event::Mode => Stale::MODE,
            Event::Input => Stale::INPUTS,
            // the history needs the focus and the close, and nothing else of a window needs a read
            Event::Window { change, id, .. } if !self.followed => {
                match change {
                    WindowChange::Focus => self.history.focus(id),
                    WindowChange::Close => {
                        self.history.close(id);
                        after.closed = true;
                    }
                    WindowChange::Title | WindowChange::Other => {}
                }
                Stale::NOTHING
            }
            Event::Window { change, id, title } => match change {
                WindowChange::Focus => {
                    self.history.focus(id);
                    Stale::TREE
                }
                WindowChange::Close => {
                    after.refocus = self
                        .history
                        .successor_after_close(&self.replies.tree, id)
                        .or_else(|| after.refocus.take());
                    self.history.close(id);
                    Stale::TREE
                }
                // a window that retitles itself in a loop would otherwise cost a read of sway's
                // whole tree each time; the event says what changed
                WindowChange::Title => {
                    if title.is_some_and(|title| self.replies.tree.set_title(id.0, title)) {
                        Stale::REPUBLISH
                    } else {
                        Stale::TREE
                    }
                }
                WindowChange::Other => Stale::TREE,
            },
            Event::Binding(command) => {
                if let Some(rest) = reply::shell_binding(&command) {
                    (self.bindings)(rest);
                }
                // `layout tabbed` and resizes change the tree without a window event
                Stale::TREE
            }
            Event::Shutdown => return Err(Error::Shutdown),
        })
    }

    /// Runs the sway command `command` stands for, resolved against the latest tree.
    async fn compositor_command(
        &mut self,
        command: atria_compositor::Command,
    ) -> Result<(), Error> {
        let (layouts, _) = compositor::keyboard(&self.replies.inputs, &self.registry);
        // the windows a command names are looked up in a tree that is current
        let unread;
        let tree = if self.followed || !command.names_a_window() {
            &self.replies.tree
        } else {
            unread = self.requests.tree().await?;
            &unread
        };
        let Some(line) = compositor::command_line(tree, &layouts, &command) else {
            debug!(
                ?command,
                "dropped: its target is gone or can't be written as one argument"
            );
            return Ok(());
        };
        self.execute(&line).await
    }

    async fn execute(&mut self, line: &str) -> Result<(), Error> {
        debug!(command = line, "running");
        for outcome in self.requests.run_command(line).await? {
            if !outcome.success {
                warn!(
                    command = line,
                    error = outcome.error.as_deref().unwrap_or("no reason given"),
                    "sway refused a command"
                );
            }
        }
        Ok(())
    }
}

/// What a burst of events leaves to do after its read.
#[derive(Debug, Default)]
struct After {
    /// The window to focus when the focus is lost, and the workspace it is on, from the tree read
    /// before the close.
    refocus: Option<(WindowId, String)>,
    /// A window closed while the tree isn't followed.
    closed: bool,
}

/// Which of sway's replies an event made stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per reply, combined by events that arrive together"
)]
struct Stale {
    tree: bool,
    workspaces: bool,
    outputs: bool,
    mode: bool,
    inputs: bool,
    /// The replies already hold the change (a title taken from its event): publish, read nothing.
    republish: bool,
}

impl Stale {
    const NOTHING: Self = Self {
        tree: false,
        workspaces: false,
        outputs: false,
        mode: false,
        inputs: false,
        republish: false,
    };
    const REPUBLISH: Self = Self {
        republish: true,
        ..Self::NOTHING
    };
    const MODE: Self = Self {
        mode: true,
        ..Self::NOTHING
    };
    const INPUTS: Self = Self {
        inputs: true,
        ..Self::NOTHING
    };
    const TREE: Self = Self {
        tree: true,
        ..Self::NOTHING
    };
    // a workspace or output event can move workspaces between outputs, change which one an output
    // shows, and resize them
    const LAYOUT: Self = Self {
        tree: true,
        workspaces: true,
        outputs: true,
        ..Self::NOTHING
    };

    /// What is read while the tree is `followed` or not: the tree is stale only if it is followed.
    fn following(self, followed: bool) -> Self {
        Self {
            tree: self.tree && followed,
            ..self
        }
    }

    fn and(self, other: Self) -> Self {
        Self {
            tree: self.tree || other.tree,
            workspaces: self.workspaces || other.workspaces,
            outputs: self.outputs || other.outputs,
            mode: self.mode || other.mode,
            inputs: self.inputs || other.inputs,
            republish: self.republish || other.republish,
        }
    }
}

/// The latest replies the state is made of.
#[derive(Debug)]
struct Replies {
    tree: Node,
    workspaces: Vec<WorkspaceReply>,
    outputs: Vec<OutputReply>,
    mode: String,
    inputs: Vec<InputReply>,
}

impl Replies {
    /// Everything but the tree, which is read once a window reads the windows.
    async fn read(requests: &mut Connection) -> Result<Self, Error> {
        Ok(Self {
            tree: Node::default(),
            workspaces: requests.workspaces().await?,
            outputs: requests.outputs().await?,
            mode: requests.binding_mode().await?,
            inputs: requests.inputs().await?,
        })
    }

    async fn read_again(&mut self, requests: &mut Connection, stale: Stale) -> Result<(), Error> {
        if stale.tree {
            self.tree = requests.tree().await?;
        }
        if stale.workspaces {
            self.workspaces = requests.workspaces().await?;
        }
        if stale.outputs {
            self.outputs = requests.outputs().await?;
        }
        if stale.mode {
            self.mode = requests.binding_mode().await?;
        }
        if stale.inputs {
            self.inputs = requests.inputs().await?;
        }
        Ok(())
    }

    fn snapshot(&self, history: &History) -> Snapshot {
        state::snapshot(&self.tree, &self.workspaces, history)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::net::UnixStream;

    use super::*;

    const TREE: &[u8] = include_bytes!("../tests/fixtures/tree.json");
    const EVENT_BIT: u32 = 1 << 31;
    const WINDOW: u32 = 3;
    const BINDING: u32 = 5;

    /// An actor over connections whose other ends nobody serves: a handler that reads nothing
    /// runs against it.
    fn idle(tree: &[u8], bindings: Bindings) -> Sway {
        let (requests, _requests_end) = UnixStream::pair().unwrap();
        let (events, _events_end) = UnixStream::pair().unwrap();
        let tree: Node = reply::parse("get_tree", tree).unwrap();
        Sway {
            bindings,
            requests: Connection::over(requests),
            events: Connection::over(events),
            history: History::seed(&tree),
            replies: Replies {
                tree,
                workspaces: Vec::new(),
                outputs: Vec::new(),
                mode: String::new(),
                inputs: Vec::new(),
            },
            registry: Arc::default(),
            followed: true,
        }
    }

    fn frame(kind: u32, payload: &serde_json::Value) -> Frame {
        Frame {
            kind: EVENT_BIT | kind,
            payload: payload.to_string().into_bytes(),
        }
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs() {
        let sway = idle(TREE, Arc::new(|_| {}));
        let events = "events".to_owned();
        let windows = "windows[()](held, ())".to_owned();
        let cases = [
            // the events follow the backend: the same with nothing read, asked or placed
            (Needs::default(), vec![events.clone()]),
            (
                Needs::default().read(CompositorView::WINDOWS),
                vec![events.clone(), windows.clone()],
            ),
            // the workspace rows hold nothing of the tree
            (
                Needs::default().read(CompositorView::WORKSPACES),
                vec![events.clone()],
            ),
            (
                Needs::default().read(SwayView::SCRATCHPAD),
                vec![events.clone(), windows.clone()],
            ),
            (
                Needs::default()
                    .read(CompositorView::WINDOWS)
                    .read(CompositorView::WORKSPACES),
                vec![events, windows],
            ),
        ];
        for (needs, expected) in cases {
            assert_eq!(sway.work(&needs).described(), expected);
        }
    }

    #[tokio::test]
    async fn events_about_windows_cost_no_read_and_no_publish_while_unread() {
        // the other ends of the connections are gone: a read would fail the handler
        let mut sway = idle(TREE, Arc::new(|_| {}));
        sway.followed = false;
        let mut ctx = Ctx::<Sway>::detached();
        let before = ctx.published().clone();
        let events = [
            serde_json::json!({"change": "title", "container": {"id": 6, "name": "renamed"}}),
            serde_json::json!({"change": "focus", "container": {"id": 5}}),
            serde_json::json!({"change": "new", "container": {"id": 99}}),
            serde_json::json!({"change": "move", "container": {"id": 6}}),
        ];
        for event in &events {
            sway.event(Ok(frame(WINDOW, event)), &mut ctx)
                .await
                .unwrap();
        }
        let binding = serde_json::json!({"change": "run", "binding": {"command": "nop atria x"}});
        sway.event(Ok(frame(BINDING, &binding)), &mut ctx)
            .await
            .unwrap();
        assert_eq!(*ctx.published(), before);
        // the focus fed the history all the same
        assert_eq!(sway.history.rank(WindowId(5)), Some(0));
    }

    #[tokio::test]
    async fn a_handler_is_a_method_that_publishes_what_the_event_changed() {
        let mut sway = idle(TREE, Arc::new(|_| {}));
        let mut ctx = Ctx::detached();
        let title = serde_json::json!({
            "change": "title", "container": {"id": 6, "name": "renamed"}
        });
        sway.event(Ok(frame(WINDOW, &title)), &mut ctx)
            .await
            .unwrap();
        let windows = &ctx.published().compositor.windows;
        assert!(windows.iter().any(|window| window.title == "renamed"));
    }

    #[tokio::test]
    async fn only_a_nop_atria_binding_reaches_the_shell() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&sent);
        let mut sway = idle(
            TREE,
            Arc::new(move |line| record.lock().unwrap().push(line.to_owned())),
        );
        let mut after = After::default();
        for command in ["nop atria call a", "exec foot", "nop atria call b"] {
            let binding = serde_json::json!({"change": "run", "binding": {"command": command}});
            let stale = sway.follow(&frame(BINDING, &binding), &mut after).unwrap();
            assert_eq!(stale, Stale::TREE);
        }
        assert_eq!(*sent.lock().unwrap(), ["call a", "call b"]);
    }

    #[tokio::test]
    async fn a_close_names_its_successor_and_the_workspace_to_check() {
        let mut sway = idle(TREE, Arc::new(|_| {}));
        let mut after = After::default();
        let close = serde_json::json!({"change": "close", "container": {"id": 6}});
        sway.follow(&frame(WINDOW, &close), &mut after).unwrap();
        assert_eq!(after.refocus, Some((WindowId(5), "1".to_owned())));
    }
}
