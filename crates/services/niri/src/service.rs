//! The [`Niri`] service: niri's event stream and requests over its socket, and the commands as
//! actions.
//!
//! **What it follows:** every event, always: niri drops a client that doesn't read the stream. The
//! windows are published only while a window reads them or calls `windows-of` or `front-of`; an
//! event that changes nothing the projection reads publishes nothing.
//!
//! **What holds the actor up:** a read of the outputs and a command are requests over niri's
//! socket, bounded by a 5 s timeout; events and actions wait for them. Both end the run when niri
//! doesn't answer.

use std::path::PathBuf;
use std::sync::Arc;

use atria_compositor::xkb::Registry;
use atria_compositor::{
    Activate, ActivateWorkspace, Close, Command, CompositorView, FrontOf, MoveToWorkspace,
    SetFloating, SetFullscreen, SetKeyboardLayout, SetMinimized, WindowsOf,
};
use atria_core::actor::{Ctx, Needs, RetryWhen, Service, Surface, Work};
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
/// - [`Error::NotConfigured`] without a socket: unavailable for good;
/// - [`Error::Connect`] when the socket is missing: unavailable until it is created again, for good
///   when its directory is gone (the path names one niri instance);
/// - [`Error::NotSupported`] for a niri before 25.08: unavailable for good, with the reason
///   `not supported`;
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

impl Service for Niri {
    const NAME: &'static str = "niri";
    type Config = NiriConfig;
    type State = NiriState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<NiriView>()
            .action(Self::set_overview_open)
            .action(Self::action);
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
    }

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
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("events", |niri| &mut niri.events, Self::events);
        if needs.reads(CompositorView::WINDOWS) {
            work.hold("windows", Self::follow_windows, Self::unfollow_windows);
        }
        work
    }

    fn retry_when(config: &NiriConfig, cause: &Error) -> RetryWhen {
        match &config.socket {
            Some(socket) if !matches!(cause, Error::NotSupported { .. }) => {
                RetryWhen::socket(socket)
            }
            _ => RetryWhen::never(),
        }
    }
}

impl Niri {
    async fn set_overview_open(
        &mut self,
        SetOverviewOpen { open }: SetOverviewOpen,
    ) -> Result<(), Error> {
        self.send(&command::set_overview_open(open)).await
    }

    /// Runs an action given as JSON, the form niri's IPC takes.
    async fn action(&mut self, Action { json }: Action) -> Result<(), Error> {
        let Some(request) = command::config_action(&json) else {
            warn!(action = json, "a niri action is one JSON object");
            return Ok(());
        };
        self.send(&request).await
    }

    async fn activate(&mut self, action: Activate) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn close(&mut self, action: Close) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn activate_workspace(&mut self, action: ActivateWorkspace) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn move_to_workspace(&mut self, action: MoveToWorkspace) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn set_floating(&mut self, action: SetFloating) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn set_fullscreen(&mut self, action: SetFullscreen) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn set_minimized(&mut self, action: SetMinimized) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    async fn set_keyboard_layout(&mut self, action: SetKeyboardLayout) -> Result<(), Error> {
        self.execute(&action.into()).await
    }

    /// A window reads the windows: they are published from now on.
    fn follow_windows(&mut self, ctx: &mut Ctx<Self>) {
        self.followed = true;
        ctx.publish(self.published());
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
            Command::SetFullscreen(..) | Command::SetMinimized(..) => None,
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

    #[tokio::test]
    async fn work_is_a_table_of_needs() {
        let niri = idle();
        let events = "events".to_owned();
        let windows = "windows[()](held, ())".to_owned();
        let cases = [
            // the events follow the backend: the same with nothing read, asked or placed
            (Needs::default(), vec![events.clone()]),
            (
                Needs::default().read(CompositorView::WINDOWS),
                vec![events.clone(), windows.clone()],
            ),
            // the workspace rows hold nothing of the windows
            (
                Needs::default().read(CompositorView::WORKSPACES),
                vec![events.clone()],
            ),
            (
                Needs::default()
                    .read(CompositorView::WINDOWS)
                    .read(CompositorView::WORKSPACES),
                vec![events, windows],
            ),
        ];
        for (needs, expected) in cases {
            assert_eq!(niri.work(&needs).described(), expected);
        }
    }
}
