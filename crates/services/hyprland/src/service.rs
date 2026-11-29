//! The [`Hyprland`] service, an actor: one connection to the event socket and one short
//! connection to the request socket per read, the state projected again from the replies on every
//! event that can change it, and actions as `dispatch` requests.
//!
//! **What it follows:** the workspaces and monitors always, which tell the focused output, and the
//! windows (`j/clients`) only while a window reads them or calls `windows-of` or `front-of`. What
//! an event says about the focus and the urgent windows is kept either way, without a read.
//!
//! **What holds the actor up:** a read or a request is a connection to Hyprland's local socket,
//! bounded by a 5 s timeout; events and actions wait for it. Both end with the run when Hyprland
//! doesn't answer.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::task::Context;

use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, Command, CompositorView, FrontOf, KeyboardLayout,
    MoveToWorkspace, SetFloating, SetFullscreen, SetKeyboardLayout, WindowId, WindowsOf,
    WorkspaceId,
};
use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;
use atria_core::ui::Ui;
use tokio::sync::OnceCell;
use tracing::{debug, info, warn};

use crate::Error;
use crate::command::{self, Selector, Syntax};
use crate::events::{self, Event};
use crate::ipc::{self, Events, Sockets};
use crate::keyboard::Keyboards;
use crate::project::{self, Replies, Snapshot};
use crate::reply::{self, ActiveWindowReply, Address, StatusReply, Version, VersionReply};
use crate::view::{
    Dispatch, HyprlandLanguage, HyprlandState, HyprlandView, MoveToSpecial, Refresh,
    SetSpecialShown,
};

/// The oldest Hyprland with a window identifier (`stableId`), which `Compositor` ids are made of.
const MINIMUM: Version = Version::new(0, 54);

/// Where a `custom` event's words for the shell go: what follows `atria ` in an `event`
/// dispatcher.
type Bindings = Arc<dyn Fn(&str) + Send + Sync>;

/// Where the service finds its backends, kept across restarts.
#[derive(Clone)]
pub struct HyprlandConfig {
    sockets: Option<Sockets>,
    bindings: Bindings,
    /// Read off the services runtime by the first run, then shared by the later ones.
    registry: Arc<OnceCell<Arc<Registry>>>,
}

impl std::fmt::Debug for HyprlandConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HyprlandConfig")
            .field("sockets", &self.sockets)
            .finish_non_exhaustive()
    }
}

impl HyprlandConfig {
    /// The machine's own: the sockets of the live instance `$HYPRLAND_INSTANCE_SIGNATURE` names
    /// ([`Sockets::from_environment`]), none where there is none (the service is then
    /// unavailable, not configured). The `event` dispatcher's text reaches the runtime's requests
    /// through `ui`: `bind = SUPER, Tab, event, atria call switcher-next` sends `call
    /// switcher-next` when pressed, without starting a process, as sway's `nop atria …` does;
    /// other `custom` events aren't sent.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        Self::new(Sockets::from_environment(), move |line| ui.request(line))
    }

    /// For Hyprland's `sockets`, with `bindings` called for each request line: for a shell that
    /// starts Hyprland itself and for tests, which never reach the user's Hyprland. Without
    /// sockets the service is unavailable, not configured.
    #[must_use]
    pub fn new(sockets: Option<Sockets>, bindings: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self {
            sockets,
            bindings: Arc::new(bindings),
            registry: Arc::default(),
        }
    }

    /// Names the keyboard layouts through `registry` instead of the one installed on the machine.
    #[must_use]
    pub fn with_xkb_registry(mut self, registry: Registry) -> Self {
        self.registry = Arc::new(OnceCell::new_with(Some(Arc::new(registry))));
        self
    }

    /// Whether the session is Hyprland's: there are sockets.
    #[must_use]
    pub fn in_session(&self) -> bool {
        self.sockets.is_some()
    }
}

/// The Hyprland service. A run connects to the event socket, reads the version, the windows,
/// workspaces and monitors, publishes the [`HyprlandState`] they make, and reads them again on
/// every event that can change it. Events that arrive together are read once; nothing is polled,
/// so a silent Hyprland wakes nothing. Fails with:
///
/// - [`Error::NotConfigured`] without sockets and [`Error::Connect`] when a socket is missing:
///   unavailable until the socket is created again;
/// - [`Error::NotSupported`] for a Hyprland before 0.54: unavailable with the reason `not
///   supported`;
/// - every other error, such as a socket that refuses connections, a broken or closed connection,
///   a request that isn't answered in time, or a reply that doesn't parse: a restart after a
///   backoff.
///
/// A command Hyprland refuses is logged; it doesn't end the run.
pub struct Hyprland {
    sockets: Sockets,
    bindings: Bindings,
    events: Events,
    syntax: Syntax,
    replies: Replies,
    tracking: Tracking,
    keyboards: Keyboards,
    /// The layouts and the active one, read only when a keyboard event says they changed.
    layouts: (Vec<KeyboardLayout>, Option<usize>),
    snapshot: Snapshot,
    /// The submap the keyboard is in; empty in the default one.
    submap: String,
    registry: Arc<Registry>,
    /// Whether the windows are read and followed: a window reads them.
    followed: bool,
}

impl std::fmt::Debug for Hyprland {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hyprland")
            .field("syntax", &self.syntax)
            .finish_non_exhaustive()
    }
}

#[service(
    state = HyprlandState,
    global(view = HyprlandView),
    global(view = CompositorView, functions(WindowsOf, FrontOf))
)]
impl Hyprland {
    async fn start(config: &HyprlandConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let sockets = config.sockets.clone().ok_or(Error::NotConfigured)?;
        // before the first read, so a change in between isn't missed
        let events = Events::connect(&sockets.events).await?;
        let reported: VersionReply = read(&sockets.requests, "j/version").await?;
        let Some(version) = Version::parse(&reported.version).filter(|version| *version >= MINIMUM)
        else {
            return Err(Error::NotSupported {
                version: reported.version,
            });
        };
        let syntax = syntax(&sockets.requests, version).await?;
        info!(version = reported.version, ?syntax, "Hyprland");

        let active: ActiveWindowReply = read(&sockets.requests, "j/activewindow").await?;
        let tracking = Tracking {
            active: Address::parse(&active.address),
            urgent: HashSet::new(),
        };
        let replies = Replies::read_layout(&sockets.requests).await?;
        let mut keyboards = Keyboards::default();
        let registry = Registry::shared(&config.registry).await;
        let layouts = keyboards.read(&read(&sockets.requests, "j/devices").await?, &registry);
        let snapshot = projected(&replies, &tracking, &layouts);
        let reported = ipc::request(&sockets.requests, "submap").await?;
        let submap = events::submap_name(&String::from_utf8_lossy(&reported)).to_owned();
        let hyprland = Self {
            sockets,
            bindings: Arc::clone(&config.bindings),
            events,
            syntax,
            replies,
            tracking,
            keyboards,
            layouts,
            snapshot,
            submap,
            registry,
            followed: false,
        };
        ctx.publish(hyprland.state());
        Ok(hyprland)
    }

    /// The events, always: the focused output and the bindings are the runtime's whatever a
    /// window reads. The windows are read once when a window reads them or calls `windows-of` or
    /// `front-of`, and followed while one does.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.source(
            "events",
            |hyprland: &mut Self, cx: &mut Context<'_>| hyprland.events.poll_batch(cx),
            Self::events,
        );
        if demand.reads(CompositorView::WINDOWS) || demand.reads(HyprlandView::SPECIAL_WORKSPACES) {
            work.held("windows", Self::follow_windows, Self::unfollow_windows);
        }
        work
    }

    async fn wait_for_backend(config: &HyprlandConfig, cause: &Error) -> Result<(), Error> {
        let Some(sockets) = &config.sockets else {
            // the environment doesn't change under a running shell
            return std::future::pending().await;
        };
        // a Hyprland that is too old doesn't change under a running instance, and a signature
        // names one instance: its directory never comes back
        if matches!(cause, Error::NotSupported { .. }) {
            return std::future::pending().await;
        }
        // either may be the one that is missing: Hyprland creates them one after the other
        for path in [&sockets.requests, &sockets.events] {
            match atria_core::wait_for_socket(path).await {
                Ok(()) => {}
                Err(atria_core::FileWatchError::Missing { .. }) => {
                    return std::future::pending().await;
                }
                Err(source) => {
                    return Err(Error::Watch {
                        path: path.clone(),
                        source,
                    });
                }
            }
        }
        Ok(())
    }

    /// Runs a dispatcher as written, as `hyprctl dispatch` does. Such dispatchers (a resize, a
    /// move) change the windows without an event, so they are read again.
    #[action]
    async fn dispatch(
        &mut self,
        Dispatch { command }: Dispatch,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(&command::dispatch(&command)).await?;
        self.read_again(ctx).await
    }

    #[action]
    async fn set_special_shown(
        &mut self,
        SetSpecialShown {
            special_workspace_id: name,
            shown,
        }: SetSpecialShown,
    ) -> Result<(), Error> {
        let unread = self.fresh(true).await?;
        let snapshot = unread.as_ref().unwrap_or(&self.snapshot);
        let shown_now = snapshot
            .special
            .iter()
            .any(|row| row.id == name && !row.monitor.is_empty());
        if shown_now == shown {
            debug!(?name, shown, "dropped: the special workspace is as wanted");
            return Ok(());
        }
        let Some(line) = command::toggle_special(self.syntax, &name) else {
            warn!(
                ?name,
                "a special workspace's name can't be written into a request"
            );
            return Ok(());
        };
        self.send(&line).await
    }

    #[action]
    async fn move_to_special(
        &mut self,
        MoveToSpecial {
            window_id,
            special_workspace_id: name,
        }: MoveToSpecial,
    ) -> Result<(), Error> {
        let unread = self.fresh(true).await?;
        let snapshot = unread.as_ref().unwrap_or(&self.snapshot);
        let id = WindowId(window_id);
        let Some(address) = snapshot
            .windows
            .get(&id)
            .or_else(|| snapshot.special_windows.get(&id))
        else {
            debug!(window = ?id.0, "dropped: the window isn't listed");
            return Ok(());
        };
        let Some(line) = command::move_to_special(self.syntax, *address, &name) else {
            warn!(
                ?name,
                "a special workspace's name can't be written into a request"
            );
            return Ok(());
        };
        self.send(&line).await
    }

    #[action]
    async fn refresh(&mut self, _: Refresh, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.read_again(ctx).await
    }

    #[action(global = CompositorView)]
    async fn activate(&mut self, action: Activate) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    #[action(global = CompositorView)]
    async fn close(&mut self, action: Close) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    #[action(global = CompositorView)]
    async fn activate_workspace(&mut self, action: ActivateWorkspace) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    #[action(global = CompositorView)]
    async fn move_to_workspace(&mut self, action: MoveToWorkspace) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    #[action(global = CompositorView)]
    async fn set_floating(&mut self, action: SetFloating) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    #[action(global = CompositorView)]
    async fn set_fullscreen(&mut self, action: SetFullscreen) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    #[action(global = CompositorView)]
    async fn set_keyboard_layout(&mut self, action: SetKeyboardLayout) -> Result<(), Error> {
        if let Some(index) = layout_index(&self.layouts.0, &action.layout_id) {
            self.keyboards.switching_to(index);
        }
        self.execute(&action.into()).await
    }
}

impl Hyprland {
    /// A window reads the windows: they are read, and followed from now on.
    async fn follow_windows(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.replies.clients = read(&self.sockets.requests, "j/clients").await?;
        self.tracking.retain_existing(&self.replies);
        self.followed = true;
        self.republish(ctx);
        Ok(())
    }

    /// No window reads them any more, or the run ends: they are dropped, and the next publish
    /// leaves them out. The state stays as it is, as it does when a run fails.
    fn unfollow_windows(&mut self, _ctx: &mut Ctx<Self>) {
        self.followed = false;
        if self.tracking.urgent.is_empty() {
            self.replies.clients = Vec::new();
        }
    }

    /// The windows are held and kept current: a window reads them, or one is urgent, which only
    /// their workspaces tell where.
    fn reading_windows(&self) -> bool {
        self.followed || !self.tracking.urgent.is_empty()
    }

    fn retitle(&mut self, address: Address, title: &str) -> Retitle {
        if !self.reading_windows() {
            return Retitle::NotRead;
        }
        match self
            .replies
            .clients
            .iter_mut()
            .find(|client| Address::parse(&client.address) == Some(address))
        {
            Some(client) => {
                title.clone_into(&mut client.title);
                Retitle::Done
            }
            None => Retitle::Unknown,
        }
    }

    fn republish(&mut self, ctx: &mut Ctx<Self>) {
        self.snapshot = projected(&self.replies, &self.tracking, &self.layouts);
        ctx.publish(self.state());
    }

    /// What both globals show.
    fn state(&self) -> HyprlandState {
        HyprlandState {
            hyprland: HyprlandView {
                language: match self.syntax {
                    Syntax::Lua => HyprlandLanguage::Lua,
                    Syntax::Dispatchers => HyprlandLanguage::Hyprlang,
                },
                submap: self.submap.clone(),
                special_workspaces: self.snapshot.special.clone(),
            },
            compositor: self.snapshot.state.clone(),
        }
    }

    /// Reads what a dispatcher may have changed without an event: the layout, and the windows
    /// while they are followed.
    async fn read_again(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.replies = if self.reading_windows() {
            Replies::read(&self.sockets.requests).await?
        } else {
            Replies::read_layout(&self.sockets.requests).await?
        };
        self.tracking.retain_existing(&self.replies);
        self.republish(ctx);
        Ok(())
    }

    /// Replies that are current, for a command that names a window while the windows aren't
    /// followed (`wanted`); none when the latest state serves.
    async fn fresh(&self, wanted: bool) -> Result<Option<Snapshot>, Error> {
        if self.followed || !wanted {
            return Ok(None);
        }
        let replies = Replies::read(&self.sockets.requests).await?;
        Ok(Some(projected(&replies, &self.tracking, &self.layouts)))
    }

    /// A batch of event lines: what each says to the state, then one read for all of them.
    async fn events(
        &mut self,
        batch: Result<Vec<String>, Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let mut stale = Stale::default();
        let mut keyboards_stale = false;
        let mut submap_changed = false;
        let mut retitled = false;
        for line in batch? {
            let event = events::parse(&line);
            if let Event::Submap(name) = &event {
                submap_changed |= *name != self.submap;
                self.submap.clone_from(name);
            }
            keyboards_stale |= matches!(event, Event::Layout | Event::Reloaded);
            debug!(?event, "event");
            if let Event::Custom(data) = &event
                && let Some(request) = events::shell_request(data)
            {
                (self.bindings)(request);
            }
            if let Event::Title(address, title) = &event {
                match self.retitle(*address, title) {
                    Retitle::Done => retitled = true,
                    Retitle::Unknown => stale = stale.and(Stale::WINDOWS),
                    Retitle::NotRead => {}
                }
            }
            stale = stale.and(self.tracking.apply(&event));
        }
        if keyboards_stale {
            let devices = read(&self.sockets.requests, "j/devices").await?;
            self.layouts = self.keyboards.read(&devices, &self.registry);
        }
        let windows = self.reading_windows() && stale.windows;
        if windows {
            self.replies = Replies::read(&self.sockets.requests).await?;
            self.tracking.retain_existing(&self.replies);
        } else if stale.layout {
            self.replies = Replies::read_layout(&self.sockets.requests).await?;
        }
        // the last urgent window got the focus or closed
        let dropped = !self.reading_windows() && !self.replies.clients.is_empty();
        if dropped {
            self.replies.clients = Vec::new();
        }
        if windows || stale.layout || retitled || dropped || keyboards_stale || submap_changed {
            self.republish(ctx);
        }
        Ok(())
    }

    /// Runs `command` against the ids of the latest state; one whose target isn't in it is
    /// dropped.
    async fn execute(&self, command: &Command) -> Result<(), Error> {
        let syntax = self.syntax;
        // the windows a command names are looked up in replies that are current
        let unread = self.fresh(command.names_a_window()).await?;
        let snapshot = unread.as_ref().unwrap_or(&self.snapshot);
        // a number no workspace has yet is made by Hyprland when it is shown or moved to
        let workspace = |id: &WorkspaceId| {
            snapshot
                .workspaces
                .get(id)
                .cloned()
                .or_else(|| Selector::of_number(id))
        };
        let lines: Option<Vec<String>> = match command {
            Command::Focus(id) => snapshot
                .windows
                .get(id)
                .map(|address| vec![command::focus_window(syntax, *address)]),
            Command::Close(id) => snapshot
                .windows
                .get(id)
                .map(|address| vec![command::close_window(syntax, *address)]),
            Command::ActivateWorkspace(id) => workspace(id)
                .and_then(|workspace| command::activate_workspace(syntax, &workspace))
                .map(|line| vec![line]),
            Command::MoveToWorkspace(id, target) => snapshot
                .windows
                .get(id)
                .zip(workspace(target))
                .and_then(|(address, workspace)| {
                    command::move_to_workspace(syntax, *address, &workspace)
                })
                .map(|line| vec![line]),
            Command::SetFloating(id, floating) => snapshot
                .windows
                .get(id)
                .map(|address| vec![command::set_floating(syntax, *address, *floating)]),
            Command::SetFullscreen(id, fullscreen) => snapshot
                .windows
                .get(id)
                .map(|address| command::set_fullscreen(syntax, *address, *fullscreen)),
            Command::SetKeyboardLayout(id) => layout_index(&snapshot.state.keyboard_layouts, id)
                .map(|index| vec![command::switch_keyboard_layout(index)]),
        };
        let Some(lines) = lines else {
            debug!(
                ?command,
                "dropped: its target isn't listed or can't be written into a request"
            );
            return Ok(());
        };
        for line in lines {
            self.send(&line).await?;
        }
        Ok(())
    }

    async fn send(&self, line: &str) -> Result<(), Error> {
        debug!(request = line, "dispatching");
        let reply = ipc::request(&self.sockets.requests, line).await?;
        if reply != b"ok" {
            warn!(
                request = line,
                reply = %String::from_utf8_lossy(&reply),
                "Hyprland refused a command"
            );
        }
        Ok(())
    }
}

/// The language `dispatch` takes: Lua for 0.57 and later and for 0.55 and 0.56 configured in Lua
/// (`j/status` says), dispatchers otherwise.
async fn syntax(requests: &Path, version: Version) -> Result<Syntax, Error> {
    if version >= Syntax::LUA_ONLY {
        return Ok(Syntax::Lua);
    }
    if version < Syntax::LUA_AVAILABLE {
        return Ok(Syntax::Dispatchers);
    }
    let status: StatusReply = read(requests, "j/status").await?;
    Ok(if status.config_provider == "lua" {
        Syntax::Lua
    } else {
        Syntax::Dispatchers
    })
}

/// The index of the layout with `id`, which `switchxkblayout` takes.
fn layout_index(layouts: &[KeyboardLayout], id: &str) -> Option<usize> {
    layouts.iter().position(|layout| layout.id == id)
}

/// The snapshot of the replies, with the keyboards' layouts.
fn projected(
    replies: &Replies,
    tracking: &Tracking,
    (layouts, active): &(Vec<KeyboardLayout>, Option<usize>),
) -> Snapshot {
    let mut snapshot = project::project(replies, tracking.active, &tracking.urgent);
    snapshot.state.keyboard_layouts.clone_from(layouts);
    snapshot.state.keyboard_layout = *active;
    snapshot
}

async fn read<T: serde::de::DeserializeOwned>(
    socket: &Path,
    request: &'static str,
) -> Result<T, Error> {
    reply::parse(request, &ipc::request(socket, request).await?)
}

impl Replies {
    async fn read(socket: &Path) -> Result<Self, Error> {
        Ok(Self {
            clients: read(socket, "j/clients").await?,
            ..Self::read_layout(socket).await?
        })
    }

    /// The workspaces and monitors, with no windows: what the focused output is made of.
    async fn read_layout(socket: &Path) -> Result<Self, Error> {
        Ok(Self {
            clients: Vec::new(),
            workspaces: read(socket, "j/workspaces").await?,
            monitors: read(socket, "j/monitors").await?,
        })
    }
}

enum Retitle {
    Done,
    /// The window isn't among the held ones: they are read again.
    Unknown,
    NotRead,
}

/// What the events of a batch made stale.
#[derive(Debug, Default, Clone, Copy)]
struct Stale {
    /// The windows, which count only while they are followed.
    windows: bool,
    /// The workspaces and monitors, which are always followed.
    layout: bool,
}

impl Stale {
    const WINDOWS: Self = Self {
        windows: true,
        layout: false,
    };
    const ALL: Self = Self {
        windows: true,
        layout: true,
    };

    fn and(self, other: Self) -> Self {
        Self {
            windows: self.windows || other.windows,
            layout: self.layout || other.layout,
        }
    }
}

/// What Hyprland tells only through events: which window has the focus, and which asked for
/// attention. Urgency is the one state the service keeps instead of reading it again: Hyprland has
/// no urgent flag in any reply, only the `urgent` event, and clears its own at the focus without a
/// word. A window leaves the set when it gets the focus (as in Hyprland) or closes.
#[derive(Debug, Default)]
struct Tracking {
    active: Option<Address>,
    urgent: HashSet<Address>,
}

impl Tracking {
    /// Applies an event, and says what it made stale.
    fn apply(&mut self, event: &Event) -> Stale {
        match event {
            Event::Workspaces | Event::Reloaded => Stale::ALL,
            Event::Windows => Stale::WINDOWS,
            Event::Active(address) => {
                self.active = *address;
                if let Some(address) = address {
                    self.urgent.remove(address);
                }
                Stale::WINDOWS
            }
            Event::Urgent(address) => {
                self.urgent.insert(*address);
                Stale::WINDOWS
            }
            Event::Closed(address) => {
                self.urgent.remove(address);
                if self.active == Some(*address) {
                    self.active = None;
                }
                Stale::WINDOWS
            }
            Event::Layout
            | Event::Title(..)
            | Event::Submap(_)
            | Event::Custom(_)
            | Event::Ignored => Stale::default(),
        }
    }

    /// Forgets the urgent windows that are gone, whose close was missed.
    fn retain_existing(&mut self, replies: &Replies) {
        self.urgent.retain(|urgent| {
            replies
                .clients
                .iter()
                .any(|client| Address::parse(&client.address) == Some(*urgent))
        });
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::Mutex;

    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::PropertyId;
    use tokio::net::UnixStream;

    use super::*;

    /// An actor over a connection nobody serves: a handler that reads nothing runs against it.
    fn idle(bindings: Bindings) -> Hyprland {
        let (events, _end) = UnixStream::pair().unwrap();
        Hyprland {
            sockets: Sockets::in_dir(Path::new("/nonexistent")),
            bindings,
            events: Events::over(events),
            syntax: Syntax::Lua,
            replies: Replies::default(),
            tracking: Tracking::default(),
            keyboards: Keyboards::default(),
            layouts: (Vec::new(), None),
            snapshot: Snapshot::default(),
            submap: String::new(),
            registry: Arc::default(),
            followed: true,
        }
    }

    fn reading(properties: &[PropertyId]) -> DemandOf<Hyprland> {
        let mut demand = Demand::default();
        for property in properties {
            demand = demand.read(*property);
        }
        demand
    }

    #[tokio::test]
    async fn work_for_is_a_table_of_demand() {
        let hyprland = idle(Arc::new(|_| {}));
        let events = "events".to_owned();
        let windows = "windows[()](held, ())".to_owned();
        let cases = [
            // the events follow the backend: the same with nothing read, asked or placed
            (reading(&[]), vec![events.clone()]),
            (
                reading(&[CompositorView::WINDOWS]),
                vec![events.clone(), windows.clone()],
            ),
            // the workspace rows hold nothing of the windows
            (reading(&[CompositorView::WORKSPACES]), vec![events.clone()]),
            (
                reading(&[CompositorView::WINDOWS, CompositorView::WORKSPACES]),
                vec![events, windows],
            ),
        ];
        for (demand, expected) in cases {
            assert_eq!(hyprland.work_for(&demand).described(), expected);
        }
    }

    #[tokio::test]
    async fn events_about_windows_cost_no_read_and_no_publish_while_unread() {
        // nothing serves the sockets: a read would fail the handler
        let mut hyprland = idle(Arc::new(|_| {}));
        hyprland.followed = false;
        let mut ctx = Ctx::<Hyprland>::detached();
        let before = ctx.published().clone();
        let batch = [
            "windowtitlev2>>5d0000a1,renamed",
            "openwindow>>5d0000a1,1,kitty,~",
            "fullscreen>>1",
            "openlayer>>panel",
            "closelayer>>panel",
            "activewindowv2>>5d0000a1",
            "closewindow>>5d0000a3",
        ]
        .map(str::to_owned)
        .to_vec();
        hyprland.events(Ok(batch), &mut ctx).await.unwrap();
        assert_eq!(*ctx.published(), before);
        // what the events tell about the focus is kept all the same
        assert_eq!(hyprland.tracking.active, Address::parse("5d0000a1"));
    }

    #[tokio::test]
    async fn a_workspace_event_reads_while_unread() {
        let mut hyprland = idle(Arc::new(|_| {}));
        hyprland.followed = false;
        let mut ctx = Ctx::<Hyprland>::detached();
        let batch = vec!["focusedmonv2>>DP-1,2".to_owned()];
        assert!(hyprland.events(Ok(batch), &mut ctx).await.is_err());
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_only_atria_events_reach_the_shell() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&sent);
        let mut hyprland = idle(Arc::new(move |line| {
            record.lock().unwrap().push(line.to_owned());
        }));
        let mut ctx = Ctx::detached();
        let batch = [
            "custom>>atria call a",
            "custom>>other",
            "bell>>",
            "custom>>atria call b",
        ]
        .map(str::to_owned)
        .to_vec();
        hyprland.events(Ok(batch), &mut ctx).await.unwrap();
        assert_eq!(*sent.lock().unwrap(), ["call a", "call b"]);
    }

    #[tokio::test]
    async fn a_closed_connection_ends_the_run() {
        let mut hyprland = idle(Arc::new(|_| {}));
        let mut ctx = Ctx::detached();
        let error = hyprland.events(Err(Error::Closed), &mut ctx).await;
        assert_matches!(error, Err(Error::Closed));
    }
}
