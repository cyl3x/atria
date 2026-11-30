//! The [`Niri`] service, an actor: one connection that streams niri's events and one that takes
//! requests, the state built from the events, and commands as actions.
//!
//! **What it follows:** everything niri says, always: its first state and every change after it
//! arrive on the stream, which the service has to read to keep niri from dropping it. The windows
//! are published only while a window reads them or calls `windows-of` or `front-of`; an event that
//! changes nothing the projection reads publishes nothing.
//!
//! **What holds the actor up:** a read of the outputs and a command are requests over niri's
//! local socket, bounded by a 5 s timeout; events and actions wait for them. Both end with the run
//! when niri doesn't answer.

use std::path::PathBuf;
use std::sync::Arc;
use std::task::Context;

use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, Command, CompositorView, FrontOf, MoveToWorkspace,
    SetFloating, SetFullscreen, SetKeyboardLayout, WindowsOf,
};
use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;
use tokio::sync::OnceCell;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::Error;
use crate::command;
use crate::ipc::{self, Events, REQUEST_TIMEOUT, Requests};
use crate::reply::{self, OutputsResponse, Version, VersionResponse};
use crate::state::{self, State};
use crate::view::{Action, NiriState, NiriView, SetOverviewOpen};

/// The oldest niri with window positions and sizes (`Window.layout`).
const MINIMUM: Version = Version::new(25, 8);

/// Where the service finds its backend, kept across restarts.
#[derive(Debug, Clone)]
pub struct NiriConfig {
    socket: Option<PathBuf>,
    /// Read off the services runtime by the first run, then shared by the later ones.
    registry: Arc<OnceCell<Arc<Registry>>>,
}

impl NiriConfig {
    /// The machine's own: the socket `$NIRI_SOCKET` names where niri listens on it
    /// ([`socket_from_environment`](ipc::socket_from_environment)), none where there is none (the
    /// service is then unavailable, not configured).
    #[must_use]
    pub fn system() -> Self {
        Self::new(ipc::socket_from_environment())
    }

    /// For niri's `socket`: for a shell that starts niri itself and for tests, which never reach
    /// the user's niri. Without a socket the service is unavailable, not configured.
    #[must_use]
    pub fn new(socket: Option<PathBuf>) -> Self {
        Self {
            socket,
            registry: Arc::default(),
        }
    }

    /// Names the keyboard layouts through `registry` instead of the one installed on the machine.
    #[must_use]
    pub fn with_xkb_registry(mut self, registry: Registry) -> Self {
        self.registry = Arc::new(OnceCell::new_with(Some(Arc::new(registry))));
        self
    }

    /// Whether the session is niri's: there is a socket.
    #[must_use]
    pub fn in_session(&self) -> bool {
        self.socket.is_some()
    }
}

/// The niri service. A run connects to niri's socket, reads the version, asks for the event
/// stream, takes the first state from it, reads the outputs and publishes the [`NiriState`] they
/// make; then it applies each event and runs the commands. Fails with:
///
/// - [`Error::NotConfigured`] without a socket and [`Error::Connect`] when the socket is missing:
///   unavailable until the socket is created again;
/// - [`Error::NotSupported`] for a niri before 25.08: unavailable with the reason `not supported`;
/// - every other error, such as a socket that refuses connections, a broken or closed connection,
///   a request that isn't answered in time, or a reply or an event that doesn't parse: a restart
///   after a backoff.
///
/// A command niri refuses is logged; it doesn't end the run.
pub struct Niri {
    requests: Requests,
    events: Events,
    state: State,
    registry: Arc<Registry>,
    /// Whether the windows are published: a window reads them.
    followed: bool,
}

impl std::fmt::Debug for Niri {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Niri").finish_non_exhaustive()
    }
}

#[service(
    state = NiriState,
    global(view = NiriView),
    global(view = CompositorView, functions(WindowsOf, FrontOf))
)]
impl Niri {
    async fn start(config: &NiriConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let socket = config.socket.as_deref().ok_or(Error::NotConfigured)?;
        let registry = Registry::shared(&config.registry).await;
        let mut requests = Requests::connect(socket).await?;
        let reported: VersionResponse = read(&mut requests, "Version", r#""Version""#).await?;
        let Some(version) = Version::parse(&reported.version).filter(|version| *version >= MINIMUM)
        else {
            return Err(Error::NotSupported {
                version: reported.version,
            });
        };
        info!(version = reported.version, ?version, "niri");

        let mut events = Events::connect(socket).await?;
        let mut state = State::default();
        timeout(REQUEST_TIMEOUT, async {
            while !state.is_started() {
                for line in std::future::poll_fn(|cx| events.poll_batch(cx)).await? {
                    state.apply(reply::parse_event(&line)?);
                }
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|_elapsed| {
            Err(Error::Timeout {
                request: "EventStream".to_owned(),
                after: REQUEST_TIMEOUT,
            })
        })?;
        state.outputs = read_outputs(&mut requests).await?;

        let niri = Self {
            requests,
            events,
            state,
            registry,
            followed: false,
        };
        ctx.publish(niri.published());
        Ok(niri)
    }

    /// The events, always: the state is kept whatever a window reads. The windows are published
    /// while a window reads them or calls `windows-of` or `front-of`.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.source(
            "events",
            |niri: &mut Self, cx: &mut Context<'_>| niri.events.poll_batch(cx),
            Self::events,
        );
        if demand.reads(CompositorView::WINDOWS) {
            work.held("windows", Self::follow_windows, Self::unfollow_windows);
        }
        work
    }

    async fn wait_for_backend(config: &NiriConfig, cause: &Error) -> Result<(), Error> {
        let Some(socket) = &config.socket else {
            // the environment doesn't change under a running shell
            return std::future::pending().await;
        };
        // a niri that is too old doesn't change under a running instance
        if matches!(cause, Error::NotSupported { .. }) {
            return std::future::pending().await;
        }
        match atria_core::wait_for_socket(socket).await {
            Ok(()) => Ok(()),
            // the socket's name holds the instance's process: its directory never comes back
            Err(atria_core::FileWatchError::Missing { .. }) => std::future::pending().await,
            Err(source) => Err(Error::Watch {
                path: socket.clone(),
                source,
            }),
        }
    }

    #[action]
    async fn set_overview_open(
        &mut self,
        SetOverviewOpen { open }: SetOverviewOpen,
    ) -> Result<(), Error> {
        self.send(&command::set_overview_open(open)).await
    }

    /// Runs an action given as JSON, the form niri's IPC takes.
    #[action]
    async fn action(&mut self, Action { json }: Action) -> Result<(), Error> {
        let Some(request) = command::config_action(&json) else {
            warn!(action = json, "a niri action is one JSON object");
            return Ok(());
        };
        self.send(&request).await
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
        self.execute(&action.into()).await
    }
}

impl Niri {
    /// A window reads the windows: they are published from now on.
    async fn follow_windows(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.followed = true;
        ctx.publish(self.published());
        Ok(())
    }

    /// No window reads them any more, or the run ends: the next publish leaves them out.
    fn unfollow_windows(&mut self, _ctx: &mut Ctx<Self>) {
        self.followed = false;
    }

    /// What both globals show.
    fn published(&self) -> NiriState {
        NiriState {
            niri: NiriView {
                overview_open: self.state.overview_open,
            },
            compositor: state::project(&self.state, &self.registry, self.followed),
        }
    }

    /// A batch of event lines: what each says to the state, then one publish for all of them.
    async fn events(
        &mut self,
        batch: Result<Vec<String>, Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let mut change = state::Change::default();
        for line in batch? {
            change = change.and(self.state.apply(reply::parse_event(&line)?));
        }
        if change.outputs {
            let outputs = read_outputs(&mut self.requests).await?;
            if outputs != self.state.outputs {
                self.state.outputs = outputs;
                change.state = true;
            }
        }
        if change.state {
            ctx.publish(self.published());
        }
        Ok(())
    }

    /// Runs `command` against the ids of the latest state; one whose target isn't in it is
    /// dropped.
    async fn execute(&mut self, command: &Command) -> Result<(), Error> {
        let state = &self.state;
        let window = |id: &atria_compositor::WindowId| {
            state::niri_window_id(id).filter(|id| state.window(*id).is_some())
        };
        let workspace = |id: &atria_compositor::WorkspaceId| {
            state::niri_workspace_id(id).filter(|id| state.has_workspace(*id))
        };
        let request = match command {
            Command::Focus(id) => window(id).map(command::focus_window),
            Command::Close(id) => window(id).map(command::close_window),
            Command::ActivateWorkspace(id) => workspace(id).map(command::focus_workspace),
            Command::MoveToWorkspace(id, target) => window(id)
                .zip(workspace(target))
                .map(|(window, workspace)| command::move_window_to_workspace(window, workspace)),
            Command::SetFloating(id, floating) => {
                window(id).map(|id| command::set_floating(id, *floating))
            }
            // niri only toggles fullscreen, and doesn't say whether a window is
            Command::SetFullscreen(..) => None,
            Command::SetKeyboardLayout(id) => state
                .layout_index(&self.registry, id)
                .map(command::switch_layout),
        };
        let Some(request) = request else {
            debug!(
                ?command,
                "dropped: its target isn't listed or niri can't do it"
            );
            return Ok(());
        };
        self.send(&request).await
    }

    async fn send(&mut self, request: &str) -> Result<(), Error> {
        debug!(request, "requesting");
        let reply = self.requests.call(request).await?;
        if let Err(error) = reply::parse::<serde_json::Value>("Action", &reply) {
            warn!(request, %error, "niri refused a command");
        }
        Ok(())
    }
}

async fn read<T: serde::de::DeserializeOwned>(
    requests: &mut Requests,
    name: &'static str,
    request: &str,
) -> Result<T, Error> {
    reply::parse(name, &requests.call(request).await?)
}

/// The logical size of each output that is on.
async fn read_outputs(
    requests: &mut Requests,
) -> Result<std::collections::HashMap<String, (u32, u32)>, Error> {
    let response: OutputsResponse = read(requests, "Outputs", r#""Outputs""#).await?;
    Ok(response
        .outputs
        .into_iter()
        .filter_map(|(name, output)| {
            let logical = output.logical?;
            Some((name, (logical.width, logical.height)))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::PropertyId;
    use tokio::net::UnixStream;

    use super::*;

    fn idle() -> Niri {
        let (requests, _) = UnixStream::pair().unwrap();
        let (events, _) = UnixStream::pair().unwrap();
        Niri {
            requests: Requests::over(requests),
            events: Events::over(events),
            state: State::default(),
            registry: Arc::default(),
            followed: false,
        }
    }

    fn reading(properties: &[PropertyId]) -> DemandOf<Niri> {
        let mut demand = Demand::default();
        for property in properties {
            demand = demand.read(*property);
        }
        demand
    }

    #[tokio::test]
    async fn work_for_is_a_table_of_demand() {
        let niri = idle();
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
            assert_eq!(niri.work_for(&demand).described(), expected);
        }
    }
}
