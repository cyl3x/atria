//! The [`Protocols`] service: one Wayland connection of its own for the run, a protocol bound
//! only while a counting window reads, asks or places something it feeds, and the compositor's
//! events published as the state of each global.
//!
//! **What keeps a protocol bound:** `wanted` turns the needs into a [`Demand`], as the crate doc's
//! table lists, and the `bind` hook applies it, binding what the connection lacks and releasing
//! what the needs dropped.
//!
//! **What holds the actor up:** nothing waits for the compositor after the start, whose first
//! round trip reads the registry on the blocking pool. Actions queue requests, and every handler
//! except those that only change the demand (`capture`, the gamma actions) ends by dispatching
//! what was read, flushing and publishing, so a request sent by dispatching (the next step of an
//! output transaction or a capture) leaves with it. Those leave it to `bind`, or to `release` once
//! nothing is wanted.
//! Encoding a captured frame and reading a clipboard pipe run on the blocking pool and as tasks,
//! and come back through the `captures` and `reads` work items.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use atria_compositor::{
    Activate, ActivateWorkspace, Close, CompositorView, FrontOf, MoveToWorkspace, SetFloating,
    SetFullscreen, SetKeyboardLayout, SetMinimized, WindowsOf,
};
use atria_core::ImageAnswer;

use atria_core::actor::{Attempt, Ctx, Done, Needs, RetryWhen, Service, Surface, Work};
use tracing::debug;

use crate::Error;
use crate::client::{CaptureRequest, Demand, Finished, ReadDone, Support, Updates, Wayland};
use crate::command::{Command, Ended, Outcome};
use crate::gamma::{GammaDemand, GammaTarget};
use crate::state::{
    CaptureFailureReason, CaptureTarget, OutputFailureReason, ProtocolsState, Shot, ToplevelId,
    WorkspaceId,
};
use crate::view::capture::{self, CaptureView, Preview, PreviewEvery};
use crate::view::clipboard::{self, ClipboardHistory, ClipboardView};
use crate::view::gamma::{self, GammaLease, GammaView};
use crate::view::input_method::{self, InputMethodKeyboard, InputMethodView};
use crate::view::outputs::{self, OutputsView};

/// The socket of the compositor this process runs under: `$WAYLAND_DISPLAY`, relative to
/// `$XDG_RUNTIME_DIR` unless it is an absolute path. `None` when either is unset.
#[must_use]
pub fn compositor_socket() -> Option<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|display| !display.is_empty())?;
    let display = PathBuf::from(display);
    if display.is_absolute() {
        return Some(display);
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty())?;
    Some(PathBuf::from(runtime).join(display))
}

/// Whether the shell may type into other clients' text fields, which the user decides outside the
/// config: the shell's own windows are typed into through `Keyboard`, and other clients only through
/// an input method, which the compositor lets every client that asks have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMethodPolicy {
    /// Never bound: the default.
    #[default]
    Off,
    /// Bound while a window places an `InputMethodKeyboard` and the seat has a touch device.
    Touch,
    /// Bound while a window places an `InputMethodKeyboard`.
    Always,
}

/// Where the service finds the compositor and what it may do there, kept across restarts.
#[derive(Debug, Clone)]
pub struct ProtocolsConfig {
    socket: Option<PathBuf>,
    /// Shared by the copies, so a shell sets it after it registered the config.
    input_method: Arc<Mutex<InputMethodPolicy>>,
}

impl ProtocolsConfig {
    /// The machine's own: the compositor at [`compositor_socket`], and no input method. Without a
    /// display the service is unavailable, not configured.
    #[must_use]
    pub fn system() -> Self {
        Self {
            socket: compositor_socket(),
            input_method: Arc::default(),
        }
    }

    /// Sets the input method policy of every copy of this config.
    pub fn set_input_method(&self, policy: InputMethodPolicy) {
        *self
            .input_method
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = policy;
    }

    /// The input method policy.
    #[must_use]
    pub fn input_method(&self) -> InputMethodPolicy {
        *self
            .input_method
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// For the compositor listening on `socket`: for a shell that starts its own compositor and
    /// for tests, which never reach the user's.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>, input_method: InputMethodPolicy) -> Self {
        Self {
            socket: Some(socket.into()),
            input_method: Arc::new(Mutex::new(input_method)),
        }
    }
}

/// The protocols service. A run connects to the compositor, reads which protocols it advertises
/// and publishes the [`ProtocolsState`] with each global's `supported`; then it binds and
/// releases protocols as the windows' needs change. A compositor without a protocol isn't an
/// error: that global's lists stay empty. Fails with:
///
/// - [`Error::Connect`], when the compositor's socket can't be connected to:
///   [`Recovery::Unavailable`](atria_core::Recovery), until a socket exists at its path;
/// - [`Error::NotConfigured`], when there is no display to connect to:
///   [`Recovery::Unavailable`](atria_core::Recovery) for good;
/// - [`Error::Connection`], when the connection breaks or the compositor kills it for a protocol
///   error: [`Recovery::Retry`](atria_core::Recovery).
pub struct Protocols {
    wayland: Wayland,
    support: Support,
    policy: InputMethodPolicy,
    /// What the needs asked the connection for the last time they were applied.
    demand: Demand,
    /// The tints `set` and `set-all` gave, which `reset` and `reset-all` take off.
    tints: GammaDemand,
    /// The stills a `capture` asked for and that are kept, by name.
    held: Vec<HeldStill>,
    /// The number of the newest capture request the connection took up.
    taken: u64,
    /// The latest frame of each target a preview is asked for.
    shots: Vec<Shot>,
    /// The stills the connection holds, by name.
    stills: Vec<(String, atria_core::Pixels)>,
    /// Whether an output change keeps the outputs bound until nothing is staged or out.
    outputs_held: bool,
    /// The test and the apply of the outputs that wait for the compositor.
    testing: Option<Attempt<OutputFailureReason>>,
    applying: Option<Attempt<OutputFailureReason>>,
    /// The captures of stills, and the saves and copies out, each by the number of its request.
    capturing: Vec<(u64, Attempt<CaptureFailureReason>)>,
    saving: Vec<(u64, Attempt<CaptureFailureReason>)>,
    copying: Vec<(u64, Attempt<CaptureFailureReason>)>,
    /// How many saves and copies were asked for.
    requests: u64,
}

/// A still a `capture` asked for, kept from the call until `discard`, or until the windows that
/// asked for it don't any more.
#[derive(Debug)]
struct HeldStill {
    name: String,
    target: CaptureTarget,
    /// The request's number, which a connection takes up once.
    number: u64,
    /// Whether a counting window has asked for the still since the call.
    asked: bool,
}

/// Whether a counting window asks for the still `name`.
fn asks(needs: &Needs<Protocols>, name: &str) -> bool {
    needs
        .queries::<capture::Still>()
        .any(|ask| ask.name == name)
}

/// Ends the attempt `pending` follows, as the call ended.
fn resolve<R: atria_core::definition::FailureReason>(
    pending: Option<Attempt<R>>,
    outcome: Outcome<R>,
) {
    if let Some(pending) = pending {
        pending.end(outcome);
    }
}

/// Numbers a request and keeps `pending` by it; the attempts a newer call replaced are let go.
fn follow(
    requests: &mut u64,
    kept: &mut Vec<(u64, Attempt<CaptureFailureReason>)>,
    pending: Option<Attempt<CaptureFailureReason>>,
) -> u64 {
    *requests = requests.wrapping_add(1);
    kept.retain(|(_, pending)| pending.is_current());
    if let Some(pending) = pending {
        kept.push((*requests, pending));
    }
    *requests
}

/// The pending attempt of request `request`, taken out of `kept`.
fn of(
    kept: &mut Vec<(u64, Attempt<CaptureFailureReason>)>,
    request: u64,
) -> Option<Attempt<CaptureFailureReason>> {
    let index = kept.iter().position(|(number, _)| *number == request)?;
    Some(kept.swap_remove(index).1)
}

impl std::fmt::Debug for Protocols {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Protocols").finish_non_exhaustive()
    }
}

impl Service for Protocols {
    const NAME: &'static str = "protocols";
    type Config = ProtocolsConfig;
    type State = ProtocolsState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<CompositorView>()
            .action(Self::activate_window)
            .action(Self::close_window)
            .action(Self::activate_workspace)
            .action(Self::move_to_workspace)
            .action(Self::set_floating)
            .action(Self::set_window_fullscreen)
            .action(Self::set_window_minimized)
            .action(Self::set_keyboard_layout)
            .function::<WindowsOf, _>()
            .function::<FrontOf, _>();
        surface
            .global::<OutputsView>()
            .failure::<OutputFailureReason>()
            .action(Self::set_enabled)
            .action(Self::set_mode)
            .action(Self::set_scale)
            .action(Self::set_transform)
            .action(Self::set_position)
            .action(Self::set_adaptive_sync)
            .action(Self::test)
            .action(Self::apply)
            .action(Self::confirm)
            .action(Self::revert)
            .action(Self::discard_outputs);
        surface
            .global::<ClipboardView>()
            .activity::<ClipboardHistory>()
            .action(Self::set_text)
            .action(Self::copy_entry)
            .action(Self::set_pinned)
            .action(Self::remove)
            .action(Self::clear_history);
        surface
            .global::<CaptureView>()
            .failure::<CaptureFailureReason>()
            .query::<Preview>()
            .query::<PreviewEvery>()
            .query::<capture::Still>()
            .action(Self::sample_at)
            .action(Self::capture)
            .action(Self::save)
            .action(Self::save_region)
            .action(Self::copy_still)
            .action(Self::copy_region)
            .action(Self::discard);
        surface
            .global::<GammaView>()
            .activity::<GammaLease>()
            .action(Self::set_gamma)
            .action(Self::set_all)
            .action(Self::reset)
            .action(Self::reset_all);
        surface
            .global::<InputMethodView>()
            .activity::<InputMethodKeyboard>()
            .action(Self::commit)
            .action(Self::delete)
            .action(Self::press)
            .action(Self::release_key);
    }

    async fn start(config: &ProtocolsConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let socket = config.socket.as_ref().ok_or(Error::NotConfigured)?;
        let wayland = Wayland::connect(socket).await?;
        let support = wayland.support();
        let mut updates = Updates::resting(config.input_method());
        support.rest(&mut updates);
        let mut state = ProtocolsState::default();
        updates.into_state(&mut state);
        ctx.publish(state);
        debug!("connected to the compositor");
        Ok(Self {
            wayland,
            support,
            policy: config.input_method(),
            demand: Demand::default(),
            tints: GammaDemand::default(),
            held: Vec::new(),
            taken: 0,
            shots: Vec::new(),
            stills: Vec::new(),
            outputs_held: false,
            testing: None,
            applying: None,
            capturing: Vec::new(),
            saving: Vec::new(),
            copying: Vec::new(),
            requests: 0,
        })
    }

    /// The connection's events, always: they are what the binds below ask for, and a compositor
    /// that goes away ends the run. The protocols are bound as the needs say.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("events", |protocols| &mut protocols.wayland, Self::events);
        work.events(
            "reads",
            |protocols| &mut protocols.wayland.reads,
            Self::read_done,
        );
        work.events(
            "captures",
            |protocols| &mut protocols.wayland.captures,
            Self::capture_done,
        );
        work.at(
            "deadline",
            self.wayland.deadline().map(Into::into),
            Self::due,
        );
        let wanted = self.wanted(needs);
        if !wanted.is_empty() {
            work.hold_with("protocols", wanted, Self::bind, Self::release);
        }
        work
    }

    /// A compositor whose socket's directory is gone ends the wait with an error, so the service
    /// tries again after a backoff: the directory may be made again.
    fn retry_when(config: &ProtocolsConfig, _cause: &Error) -> RetryWhen {
        match &config.socket {
            Some(socket) => {
                let socket = socket.clone();
                RetryWhen::from_future(async move { atria_core::wait_for_socket(&socket).await })
            }
            None => RetryWhen::never(),
        }
    }
}

impl Protocols {
    fn activate_window(&mut self, action: Activate, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.act(Command::Activate(ToplevelId(action.window_id)), ctx)
    }

    fn close_window(&mut self, action: Close, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.act(Command::Close(ToplevelId(action.window_id)), ctx)
    }

    fn activate_workspace(
        &mut self,
        action: ActivateWorkspace,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.act(
            Command::ActivateWorkspace(WorkspaceId(action.workspace_id)),
            ctx,
        )
    }

    fn set_window_fullscreen(
        &mut self,
        action: SetFullscreen,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.act(
            Command::SetFullscreen {
                id: ToplevelId(action.window_id),
                fullscreen: action.fullscreen,
            },
            ctx,
        )
    }

    fn set_window_minimized(
        &mut self,
        action: SetMinimized,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.act(
            Command::SetMinimized {
                id: ToplevelId(action.window_id),
                minimized: action.minimized,
            },
            ctx,
        )
    }

    /// No protocol moves a window to a workspace.
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_value,
        clippy::unnecessary_wraps,
        reason = "an action handler has the shape of the others"
    )]
    fn move_to_workspace(
        &mut self,
        action: MoveToWorkspace,
        _: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        debug!(?action, "dropped: the protocols can't move a window");
        Ok(())
    }

    /// No protocol floats a window.
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_value,
        clippy::unnecessary_wraps,
        reason = "an action handler has the shape of the others"
    )]
    fn set_floating(&mut self, action: SetFloating, _: &mut Ctx<Self>) -> Result<(), Error> {
        debug!(?action, "dropped: the protocols can't float a window");
        Ok(())
    }

    /// The protocols know no keyboard layouts.
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_value,
        clippy::unnecessary_wraps,
        reason = "an action handler has the shape of the others"
    )]
    fn set_keyboard_layout(
        &mut self,
        action: SetKeyboardLayout,
        _: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        debug!(?action, "dropped: the protocols have no keyboard layouts");
        Ok(())
    }

    fn set_enabled(
        &mut self,
        action: outputs::SetEnabled,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.stage(action.staged(), ctx)
    }

    fn set_mode(&mut self, action: outputs::SetMode, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.stage(action.staged(), ctx)
    }

    fn set_scale(&mut self, action: outputs::SetScale, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.stage(action.staged(), ctx)
    }

    fn set_transform(
        &mut self,
        action: outputs::SetTransform,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.stage(action.staged(), ctx)
    }

    fn set_position(
        &mut self,
        action: outputs::SetPosition,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.stage(action.staged(), ctx)
    }

    fn set_adaptive_sync(
        &mut self,
        action: outputs::SetAdaptiveSync,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.stage(action.staged(), ctx)
    }

    fn test(&mut self, _: outputs::Test, ctx: &mut Ctx<Self>) -> Done<OutputFailureReason, Error> {
        self.hold_outputs(ctx);
        self.testing = Some(ctx.attempt());
        self.send(&Command::TestOutputs, ctx)?;
        Ok(())
    }

    fn apply(
        &mut self,
        outputs::Apply { confirm_within }: outputs::Apply,
        ctx: &mut Ctx<Self>,
    ) -> Done<OutputFailureReason, Error> {
        self.hold_outputs(ctx);
        self.applying = Some(ctx.attempt());
        self.send(&Command::ApplyOutputs { confirm_within }, ctx)?;
        Ok(())
    }

    fn confirm(&mut self, _: outputs::Confirm, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.send(&Command::ConfirmOutputs, ctx)
    }

    fn revert(&mut self, _: outputs::Revert, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.send(&Command::RevertOutputs, ctx)
    }

    fn discard_outputs(&mut self, _: outputs::Discard, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.send(&Command::DiscardOutputs, ctx)
    }

    fn set_text(&mut self, action: clipboard::SetText, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.send(&Command::SetClipboardText(action.text), ctx)
    }

    fn copy_entry(
        &mut self,
        clipboard::Copy { entry_id }: clipboard::Copy,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(&Command::CopyEntry(entry_id), ctx)
    }

    fn set_pinned(
        &mut self,
        clipboard::SetPinned { entry_id, pinned }: clipboard::SetPinned,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(
            &Command::PinEntry {
                id: entry_id,
                pinned,
            },
            ctx,
        )
    }

    fn remove(
        &mut self,
        clipboard::Remove { entry_id }: clipboard::Remove,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(&Command::RemoveEntry(entry_id), ctx)
    }

    fn clear_history(
        &mut self,
        _: clipboard::ClearHistory,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(&Command::ClearHistory, ctx)
    }

    fn sample_at(
        &mut self,
        capture::SampleAt { output, x, y, size }: capture::SampleAt,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(&Command::SampleAt { output, x, y, size }, ctx)
    }

    fn capture(
        &mut self,
        capture::Capture { name, target }: capture::Capture,
        ctx: &mut Ctx<Self>,
    ) -> Done<CaptureFailureReason> {
        let number = follow(&mut self.requests, &mut self.capturing, Some(ctx.attempt()));
        let asked = asks(ctx.needs(), &name);
        let was_asked = self.held.iter().any(|held| held.name == name && held.asked);
        self.held.retain(|held| held.name != name);
        self.held.push(HeldStill {
            name,
            target: target.into(),
            number,
            asked: asked || was_asked,
        });
        Ok(())
    }

    fn save(
        &mut self,
        capture::Save { name, path }: capture::Save,
        ctx: &mut Ctx<Self>,
    ) -> Done<CaptureFailureReason, Error> {
        let pending = ctx.attempt();
        self.save_still(name, &path, None, Some(pending), ctx)?;
        Ok(())
    }

    /// A save of a region reports on `save`'s attempt, which the person sees as one.
    fn save_region(
        &mut self,
        capture::SaveRegion { name, path, region }: capture::SaveRegion,
        ctx: &mut Ctx<Self>,
    ) -> Done<CaptureFailureReason, Error> {
        let pending = ctx.attempt();
        self.save_still(name, &path, Some(region), Some(pending), ctx)?;
        Ok(())
    }

    fn copy_still(
        &mut self,
        capture::Copy { name }: capture::Copy,
        ctx: &mut Ctx<Self>,
    ) -> Done<CaptureFailureReason, Error> {
        let pending = ctx.attempt();
        self.copy(name, None, Some(pending), ctx)?;
        Ok(())
    }

    /// A copy of a region reports on `copy`'s attempt, which the person sees as one.
    fn copy_region(
        &mut self,
        capture::CopyRegion { name, region }: capture::CopyRegion,
        ctx: &mut Ctx<Self>,
    ) -> Done<CaptureFailureReason, Error> {
        let pending = ctx.attempt();
        self.copy(name, Some(region), Some(pending), ctx)?;
        Ok(())
    }

    fn discard(
        &mut self,
        capture::Discard { name }: capture::Discard,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.held.retain(|held| held.name != name);
        self.send(&Command::DiscardStill(name), ctx)
    }

    fn set_gamma(&mut self, action: gamma::Set) {
        let tint = gamma::tint(action.temperature, action.brightness);
        self.tints
            .set(GammaTarget::Output(action.output_id), Some(tint));
    }

    fn set_all(
        &mut self,
        gamma::SetAll {
            temperature,
            brightness,
        }: gamma::SetAll,
    ) {
        let tint = gamma::tint(temperature, brightness);
        self.tints.set(GammaTarget::All, Some(tint));
    }

    fn reset(&mut self, action: gamma::Reset) {
        self.tints.set(GammaTarget::Output(action.output_id), None);
    }

    fn reset_all(&mut self, _: gamma::ResetAll) {
        self.tints.clear();
    }

    fn commit(&mut self, action: input_method::Commit, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.send(&Command::CommitText(action.text), ctx)
    }

    fn delete(
        &mut self,
        input_method::Delete { before, after }: input_method::Delete,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let (Some(before), Some(after)) = (input_method::count(before), input_method::count(after))
        else {
            return Ok(());
        };
        self.send(&Command::DeleteSurrounding { before, after }, ctx)
    }

    fn press(&mut self, action: input_method::Press, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.send(&Command::PressKey(action.key), ctx)
    }

    fn release_key(
        &mut self,
        action: input_method::Release,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.send(&Command::ReleaseKey(action.key), ctx)
    }
}

impl Protocols {
    /// What the needs ask of the connection now. A pure function of the needs and the fields.
    fn wanted(&self, needs: &Needs<Self>) -> Demand {
        let shots: Vec<capture::Wanted> = needs
            .queries::<Preview>()
            .map(Preview::wanted)
            .chain(needs.queries::<PreviewEvery>().map(PreviewEvery::wanted))
            .collect();
        let mut previews: Vec<CaptureTarget> = Vec::with_capacity(shots.len());
        let mut live_previews: Vec<CaptureTarget> = Vec::new();
        for shot in &shots {
            if !previews.contains(&shot.target) {
                previews.push(shot.target.clone());
            }
            if shot.every.is_some() && !live_previews.contains(&shot.target) {
                live_previews.push(shot.target.clone());
            }
        }
        let asked: Vec<String> = needs
            .queries::<capture::Still>()
            .map(|ask| ask.name.clone())
            .collect();
        let lease = needs.placed::<GammaLease>().map(GammaLease::tint);
        let sample = needs.reads(CaptureView::SAMPLE) || needs.reads(CaptureView::SAMPLE_COLOR);
        Demand {
            sample,
            toplevels_listed: needs.reads(CaptureView::WINDOWS)
                || needs.reads(CompositorView::WINDOWS),
            toplevels: needs.reads(CaptureView::WINDOWS)
                || needs.reads(CompositorView::WINDOWS)
                || needs.reads(CompositorView::WORKSPACES)
                || self.wayland.waits_for_windows()
                || previews
                    .iter()
                    .chain(self.held.iter().map(|held| &held.target))
                    .any(|target| matches!(target, CaptureTarget::Toplevel(_))),
            workspaces: needs.reads(CompositorView::WORKSPACES)
                || self.wayland.waits_for_workspaces(),
            outputs: needs.reads(OutputsView::OUTPUTS)
                || needs.reads(CompositorView::WORKSPACES)
                || self.outputs_held
                || sample,
            clipboard: needs.reads(ClipboardView::SELECTION),
            clipboard_history: needs
                .placed::<ClipboardHistory>()
                .map(ClipboardHistory::quota_bytes),
            preview_interval: shots.iter().filter_map(|shot| shot.every).min(),
            preview_size: shots
                .iter()
                .map(|shot| shot.pixels)
                .reduce(|most, next| (most.0.max(next.0), most.1.max(next.1))),
            previews,
            live_previews,
            asked: asked.clone(),
            stills: self.kept(&asked),
            captures: self.requests_of_held(),
            captures_taken: self.taken,
            gamma_display: needs.reads(GammaView::OUTPUTS),
            gamma: GammaDemand {
                all: lease.or(self.tints.all),
                outputs: self.tints.outputs.clone(),
            },
            gamma_leased: lease.is_some(),
            input_method: needs.placed::<InputMethodKeyboard>().is_some(),
            input_method_policy: self.policy,
        }
    }

    /// The names of the stills to keep: those asked for and those held.
    fn kept(&self, asked: &[String]) -> Vec<String> {
        let mut names: Vec<String> = asked
            .iter()
            .cloned()
            .chain(self.held.iter().map(|held| held.name.clone()))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn requests_of_held(&self) -> Vec<CaptureRequest> {
        self.held
            .iter()
            .map(|held| CaptureRequest {
                number: held.number,
                name: held.name.clone(),
                target: held.target.clone(),
            })
            .collect()
    }

    /// Sends a request for a window or a workspace. While its protocol isn't bound it is kept,
    /// and the protocol is bound until the target is known or the request is given up on, so a
    /// key binding's call works with no window reading the lists.
    fn act(&mut self, command: Command, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        if self.wayland.act(command) {
            let wanted = self.wanted(ctx.needs());
            self.apply_demand(&wanted);
        }
        self.settle(ctx)
    }

    /// Sends the request, then dispatches, flushes and publishes what that brought.
    fn send(&mut self, command: &Command, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.wayland.command(command);
        self.settle(ctx)
    }

    fn stage(
        &mut self,
        (id, change): (crate::state::OutputId, crate::outputs::OutputChange),
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.hold_outputs(ctx);
        self.send(&Command::SetOutput { id, change }, ctx)
    }

    /// Binds the outputs for a change that no window reads them for, until nothing is staged or
    /// out. The change is sent next, so the bind is not settled here.
    fn hold_outputs(&mut self, ctx: &Ctx<Self>) {
        if self.outputs_held {
            return;
        }
        self.outputs_held = true;
        let wanted = self.wanted(ctx.needs());
        self.apply_demand(&wanted);
    }

    /// Dispatching can queue requests (the next step of a transaction or a capture), and nothing
    /// wakes the actor to send them later: so every handler ends here, except those that only
    /// change the demand (`capture`, the gamma actions), which `bind` or `release` settles after.
    fn settle(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.wayland.dispatch()?;
        self.wayland.run_waiting();
        self.wayland.flush()?;
        // a global the compositor adds or withdraws changes what is supported
        let support = self.wayland.support();
        if support != self.support {
            self.support = support;
            ctx.update(|state| support.apply(state));
        }
        if self.outputs_held && self.wayland.outputs_idle() {
            self.outputs_held = false;
        }
        let updates = self.wayland.take_updates();
        self.publish(updates, ctx);
        for ended in self.wayland.take_ended() {
            self.end(ended);
        }
        Ok(())
    }

    /// Ends the attempt of the call that `ended`.
    fn end(&mut self, ended: Ended) {
        match ended {
            Ended::Test(outcome) => resolve(self.testing.take(), outcome),
            Ended::Apply(outcome) => resolve(self.applying.take(), outcome),
            Ended::Capture { request, outcome } => {
                resolve(of(&mut self.capturing, request), outcome);
            }
            Ended::Save { request, outcome } => resolve(of(&mut self.saving, request), outcome),
            Ended::Copy { request, outcome } => resolve(of(&mut self.copying, request), outcome),
        }
    }

    /// Publishes what changed. The preview frames are the answers of asks, not state: a frame
    /// that changes nothing else wakes no global.
    fn publish(&mut self, mut updates: Updates, ctx: &mut Ctx<Self>) {
        self.support.rest(&mut updates);
        let frames = updates.capture.as_mut().map(|capture| {
            self.shots = std::mem::take(&mut capture.previews);
            self.stills = std::mem::take(&mut capture.stills);
        });
        if !updates.is_empty() {
            ctx.update(|state| updates.into_state(state));
        }
        if frames.is_some() {
            self.answer_previews(ctx);
            self.answer_stills(ctx);
        }
    }

    /// Answers each still asked for with its picture, or with none while it has none.
    fn answer_stills(&self, ctx: &mut Ctx<Self>) {
        let asked: Vec<capture::Still> = ctx.needs().queries::<capture::Still>().cloned().collect();
        for ask in asked {
            let pixels = self
                .stills
                .iter()
                .find(|(name, _)| *name == ask.name)
                .map(|(_, pixels)| pixels.clone());
            ctx.answer(&ask, ImageAnswer(pixels));
        }
    }

    /// Answers each preview asked for with the latest frame of its target, once it has one.
    fn answer_previews(&self, ctx: &mut Ctx<Self>) {
        let pictures = |target: &CaptureTarget| {
            self.shots
                .iter()
                .find(|shot| shot.target == *target)
                .and_then(|shot| shot.pixels.clone())
        };
        let once: Vec<Preview> = ctx.needs().queries::<Preview>().cloned().collect();
        for ask in once {
            if let Some(pixels) = pictures(&ask.wanted().target) {
                ctx.answer(&ask, ImageAnswer(Some(pixels)));
            }
        }
        let live: Vec<PreviewEvery> = ctx.needs().queries::<PreviewEvery>().cloned().collect();
        for ask in live {
            if let Some(pixels) = pictures(&ask.wanted().target) {
                ctx.answer(&ask, ImageAnswer(Some(pixels)));
            }
        }
    }

    /// Sends a save of the still. The attempt of `pending`, kept while it is the latest, ends with
    /// the file written or the reason it wasn't.
    fn save_still(
        &mut self,
        name: String,
        path: &str,
        region: Option<crate::state::Region>,
        pending: Option<Attempt<CaptureFailureReason>>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let path = capture::in_home(path, std::env::var_os("HOME"));
        let request = follow(&mut self.requests, &mut self.saving, pending);
        self.send(
            &Command::SaveStill {
                request,
                name,
                path,
                region,
            },
            ctx,
        )
    }

    /// Sends a copy of the still, as `save_still` sends a save.
    fn copy(
        &mut self,
        name: String,
        region: Option<crate::state::Region>,
        pending: Option<Attempt<CaptureFailureReason>>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let request = follow(&mut self.requests, &mut self.copying, pending);
        self.send(
            &Command::CopyStill {
                request,
                name,
                region,
            },
            ctx,
        )
    }

    /// The compositor sent something, or the connection broke.
    fn events(&mut self, read: Result<(), Error>, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        read?;
        self.settle(ctx)
    }

    /// A read of the selection ended.
    fn read_done(&mut self, done: ReadDone, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.wayland.read_done(done);
        self.settle(ctx)
    }

    /// A capture task ended.
    fn capture_done(&mut self, finished: Finished, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.wayland.capture_finished(finished);
        self.settle(ctx)
    }

    /// The confirmation of an output change ran out, or a capture is due.
    fn due(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.wayland.expire();
        self.settle(ctx)
    }

    /// Hands the connection `wanted`, and notes the still requests it took up.
    fn apply_demand(&mut self, wanted: &Demand) {
        // a still that windows asked for and don't any more is let go
        self.held.retain_mut(|held| {
            let asked = wanted.asked.contains(&held.name);
            held.asked |= asked;
            asked || !held.asked
        });
        self.demand = Demand {
            stills: self.kept(&wanted.asked),
            captures: self.requests_of_held(),
            ..wanted.clone()
        };
        self.wayland.apply(&mut self.demand);
        self.taken = self.demand.captures_taken;
    }

    /// The needs changed: binds what they add and releases what they drop.
    fn bind(&mut self, wanted: &Demand, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.apply_demand(wanted);
        self.settle(ctx)?;
        self.answer_previews(ctx);
        self.answer_stills(ctx);
        Ok(())
    }

    /// Nothing is wanted any more, or the run ends.
    fn release(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.demand = Demand {
            input_method_policy: self.policy,
            ..Demand::default()
        };
        self.wayland.apply(&mut self.demand);
        self.settle(ctx)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::Pixels;
    use atria_core::definition::{Demanded, Service as _, check_generated};

    use super::*;
    use std::time::Duration;

    use crate::state::OutputId;
    use crate::testing::EmptyCompositor;
    use crate::view::capture::{CaptureKind, CaptureTargetRef};
    use atria_core::definition::Length;

    /// The service on a compositor with no globals, and a context to run its handlers in.
    async fn started() -> (Protocols, Ctx<Protocols>, EmptyCompositor) {
        let compositor = EmptyCompositor::start();
        let mut ctx = Ctx::detached();
        let config = ProtocolsConfig::new(&compositor.socket, InputMethodPolicy::Always);
        let protocols = Protocols::start(&config, &mut ctx).await.expect("a start");
        (protocols, ctx, compositor)
    }

    fn target(name: &str) -> CaptureTargetRef {
        CaptureTargetRef {
            kind: CaptureKind::Output,
            id: name.into(),
        }
    }

    fn still_of(name: &str) -> capture::Still {
        capture::Still { name: name.into() }
    }

    fn capture_as(name: &str, output: &str) -> capture::Capture {
        capture::Capture {
            name: name.into(),
            target: target(output),
        }
    }

    fn preview(name: &str, width: f64) -> Preview {
        Preview {
            target: target(name),
            width: Length(width),
            height: Length(90.0),
            window_scale: 1.0,
        }
    }

    #[test]
    fn the_generated_files_are_the_committed_ones() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        // `Compositor`'s file lives in its own crate
        check_generated(&Protocols::definition().without_global("Compositor"), &dir)
            .unwrap_or_else(|error| panic!("{error}"));
        let shared = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../compositor/ui/compositor.slint"),
        )
        .unwrap();
        let definition = Protocols::definition();
        let global = definition
            .globals
            .iter()
            .find(|global| global.name == "Compositor")
            .expect("the protocols declare Compositor");
        assert_eq!(global.slint(), shared, "the shared file is the global's");
    }

    #[tokio::test]
    async fn work_follows_the_connection_always_and_binds_what_the_windows_use() {
        let (protocols, _ctx, _compositor) = started().await;
        let described = |needs: Needs<Protocols>| {
            let work = protocols.work(&needs).described();
            work.iter()
                .map(|item| item.split('[').next().unwrap_or("").to_owned())
                .collect::<Vec<_>>()
        };
        let sources = ["events", "reads", "captures"];

        assert_eq!(
            described(Needs::default()),
            sources,
            "nothing is bound at rest"
        );
        for read in [
            CaptureView::WINDOWS,
            CompositorView::WORKSPACES,
            OutputsView::OUTPUTS,
            ClipboardView::SELECTION,
            GammaView::OUTPUTS,
        ] {
            let items = described(Needs::default().read(read));
            assert_eq!(items.len(), sources.len() + 1, "{read:?}: {items:?}");
            assert_eq!(items.last().map(String::as_str), Some("protocols"));
        }
        for needs in [
            Needs::default().query(still_of("a")),
            Needs::default().place(ClipboardHistory::default()),
            Needs::default().place(GammaLease::default()),
            Needs::default().place(InputMethodKeyboard),
        ] {
            // a lease with no tint wants nothing; the others do
            let items = described(needs);
            assert!(items.len() >= sources.len(), "{items:?}");
        }
    }

    #[tokio::test]
    async fn the_sample_is_wanted_while_a_window_reads_it_and_binds_capture_and_the_outputs() {
        let (protocols, _ctx, _compositor) = started().await;

        let nothing = protocols.wanted(&Needs::default());
        assert!(!nothing.sample && !nothing.wants_capture() && !nothing.outputs);

        for needs in [
            Needs::default().read(CaptureView::SAMPLE),
            Needs::default().read(CaptureView::SAMPLE_COLOR),
        ] {
            let wanted = protocols.wanted(&needs);
            assert!(wanted.sample && wanted.wants_capture() && wanted.outputs);
        }
    }

    #[tokio::test]
    async fn an_ask_of_every_zero_does_not_repeat() {
        let (protocols, _ctx, _compositor) = started().await;
        let every = |name: &str, millis: u64| PreviewEvery {
            target: target(name),
            width: Length(10.0),
            height: Length(10.0),
            interval: Duration::from_millis(millis),
            window_scale: 1.0,
        };

        let still = protocols.wanted(&Needs::default().query(every("A", 0)));
        assert_eq!(still.live_previews, []);
        assert_eq!(still.preview_interval, None);

        let mixed = protocols.wanted(&Needs::default().query(every("A", 0)).query(every("B", 500)));
        assert_eq!(mixed.preview_interval, Some(Duration::from_millis(500)));
        assert_eq!(
            mixed.live_previews,
            [CaptureTarget::Output(OutputId("B".into()))]
        );
    }

    #[tokio::test]
    async fn the_windows_demand_is_what_the_connection_is_asked_for() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        let needs = Needs::default()
            .query(preview("A", 160.0))
            .query(preview("A", 320.0))
            .query(PreviewEvery {
                target: target("B"),
                width: Length(100.0),
                height: Length(50.0),
                interval: Duration::from_millis(500),
                window_scale: 2.0,
            })
            .read(CaptureView::WINDOWS)
            .place(ClipboardHistory { quota: 4096.0 })
            .place(InputMethodKeyboard);

        let wanted = protocols.wanted(&needs);

        assert!(wanted.toplevels && !wanted.workspaces && !wanted.outputs && !wanted.clipboard);
        assert_eq!(wanted.clipboard_history, Some(4096));
        assert_eq!(
            wanted.previews,
            [
                CaptureTarget::Output(OutputId("A".into())),
                CaptureTarget::Output(OutputId("B".into()))
            ],
            "a target once"
        );
        assert_eq!(
            wanted.live_previews,
            [CaptureTarget::Output(OutputId("B".into()))]
        );
        assert_eq!(wanted.preview_interval, Some(Duration::from_millis(500)));
        assert_eq!(wanted.preview_size, Some((320, 100)));
        assert!(wanted.input_method && !wanted.wants_still());

        protocols
            .capture(capture_as("shot", "A"), &mut ctx)
            .expect("a request");
        let wanted = protocols.wanted(&Needs::default());
        assert!(wanted.wants_still(), "a request is a demand of its own");
        assert_eq!(wanted.stills, ["shot"]);
        assert_eq!(wanted.captures.len(), 1);
    }

    #[tokio::test]
    async fn compositor_binds_the_windows_and_the_workspaces_with_what_they_need() {
        let (protocols, _ctx, _compositor) = started().await;

        let windows = protocols.wanted(&Needs::default().read(CompositorView::WINDOWS));
        assert!(windows.toplevels && !windows.workspaces && !windows.outputs);

        // a workspace is focused by the focused window's output, and sized by the outputs
        let workspaces = protocols.wanted(&Needs::default().read(CompositorView::WORKSPACES));
        assert!(workspaces.toplevels && workspaces.workspaces && workspaces.outputs);

        let rest = protocols.wanted(&Needs::default());
        assert!(
            !rest.toplevels && !rest.workspaces && !rest.outputs,
            "nothing at rest"
        );
    }

    #[tokio::test]
    async fn a_still_of_a_window_binds_the_window_list_while_it_is_held() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        let window = CaptureTargetRef {
            kind: CaptureKind::Toplevel,
            id: "w".into(),
        };
        protocols
            .capture(
                capture::Capture {
                    name: "w".into(),
                    target: window,
                },
                &mut ctx,
            )
            .expect("a request");
        assert!(protocols.wanted(&Needs::default()).toplevels);

        protocols.held.clear();
        assert!(!protocols.wanted(&Needs::default()).toplevels);
    }

    fn held_names(protocols: &Protocols) -> Vec<&str> {
        protocols
            .held
            .iter()
            .map(|held| held.name.as_str())
            .collect()
    }

    #[tokio::test]
    async fn a_still_is_kept_while_a_window_asks_for_it_and_until_discard() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        let asking = Needs::default().query(still_of("shot"));
        protocols
            .capture(capture_as("shot", "A"), &mut ctx)
            .expect("a request");

        let wanted = protocols.wanted(&asking);
        protocols.bind(&wanted, &mut ctx).expect("a bind");
        assert_eq!(held_names(&protocols), ["shot"]);

        let wanted = protocols.wanted(&Needs::default());
        protocols.bind(&wanted, &mut ctx).expect("a bind");
        assert!(
            protocols.held.is_empty() && wanted.wants_still() && protocols.demand.stills.is_empty(),
            "the window stopped asking"
        );

        // never asked: held until the discard
        protocols
            .capture(capture_as("freeze", "A"), &mut ctx)
            .expect("a request");
        let wanted = protocols.wanted(&Needs::default());
        protocols.bind(&wanted, &mut ctx).expect("a bind");
        assert_eq!(held_names(&protocols), ["freeze"]);
        protocols
            .discard(
                capture::Discard {
                    name: "freeze".into(),
                },
                &mut ctx,
            )
            .expect("a discard");
        assert!(protocols.held.is_empty());
    }

    #[tokio::test]
    async fn a_still_asked_for_at_the_call_is_dropped_when_the_window_stops_asking() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        ctx.set_needs(&Needs::default().query(still_of("shot")));

        protocols
            .capture(capture_as("shot", "A"), &mut ctx)
            .expect("a request");
        let wanted = protocols.wanted(ctx.needs());
        protocols.bind(&wanted, &mut ctx).expect("a bind");
        let wanted = protocols.wanted(&Needs::default());
        protocols.bind(&wanted, &mut ctx).expect("a bind");

        assert!(
            protocols.held.is_empty(),
            "asked at the call counts as asked, so it ends with the window"
        );
    }

    #[tokio::test]
    async fn two_names_are_held_at_once_and_a_discard_keeps_the_other() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        protocols
            .capture(capture_as("a", "A"), &mut ctx)
            .expect("a request");
        protocols
            .capture(capture_as("b", "B"), &mut ctx)
            .expect("a request");
        let wanted = protocols.wanted(&Needs::default());
        assert_eq!(wanted.stills, ["a", "b"]);
        let numbers: Vec<_> = wanted
            .captures
            .iter()
            .map(|request| request.number)
            .collect();
        assert_eq!(numbers.len(), 2);
        assert_ne!(numbers[0], numbers[1], "each capture has its own number");

        protocols
            .discard(capture::Discard { name: "a".into() }, &mut ctx)
            .expect("a discard");

        assert_eq!(held_names(&protocols), ["b"]);
    }

    #[tokio::test]
    async fn a_capture_of_the_same_name_replaces_its_request() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        protocols
            .capture(capture_as("a", "A"), &mut ctx)
            .expect("a request");
        protocols
            .capture(capture_as("a", "B"), &mut ctx)
            .expect("a request");

        let wanted = protocols.wanted(&Needs::default());

        assert_eq!(wanted.captures.len(), 1);
        assert_eq!(
            wanted.captures[0].target,
            CaptureTarget::Output(OutputId("B".into()))
        );
    }

    #[tokio::test]
    async fn a_still_is_answered_with_its_picture_and_empty_before_and_after() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        let (a, b) = (still_of("a"), still_of("b"));
        ctx.set_needs(&Needs::default().query(a.clone()).query(b.clone()));
        let pixels = Pixels::new(2, 1, &[7; 8]).expect("pixels");

        protocols.answer_stills(&mut ctx);
        assert_eq!(
            ctx.answer_of(&a),
            Some(&ImageAnswer(None)),
            "not captured yet"
        );

        protocols.stills = vec![("a".into(), pixels.clone())];
        protocols.answer_stills(&mut ctx);
        assert_eq!(ctx.answer_of(&a), Some(&ImageAnswer(Some(pixels))));
        assert_eq!(ctx.answer_of(&b), Some(&ImageAnswer(None)), "another name");

        protocols.stills.clear();
        protocols.answer_stills(&mut ctx);
        assert_eq!(ctx.answer_of(&a), Some(&ImageAnswer(None)), "discarded");
    }

    #[tokio::test]
    async fn a_tint_set_for_all_comes_back_when_a_lease_ends() {
        let (mut protocols, _ctx, _compositor) = started().await;
        protocols.set_all(gamma::SetAll {
            temperature: 4500,
            brightness: 1.0,
        });
        let lease = GammaLease {
            temperature: 3500,
            brightness: 0.5,
        };

        let leased = protocols.wanted(&Needs::default().place(lease));
        assert_eq!(leased.gamma.all, Some(crate::Tint::new(3500, 0.5)));
        assert!(leased.gamma_leased);

        let ended = protocols.wanted(&Needs::default());
        assert_eq!(ended.gamma.all, Some(crate::Tint::new(4500, 1.0)));
        assert!(!ended.gamma_leased);
    }

    #[tokio::test]
    async fn a_preview_is_answered_with_the_latest_frame_of_its_target() {
        let (mut protocols, mut ctx, _compositor) = started().await;
        let (small, large) = (preview("A", 160.0), preview("B", 160.0));
        ctx.set_needs(&Needs::default().query(small.clone()).query(large.clone()));
        let pixels = Pixels::new(2, 1, &[7; 8]).expect("pixels");
        protocols.shots = vec![Shot {
            target: CaptureTarget::Output(OutputId("A".into())),
            pixels: Some(pixels.clone()),
            source_width: 1920,
            source_height: 1080,
        }];

        protocols.answer_previews(&mut ctx);

        assert_eq!(ctx.answer_of(&small), Some(&ImageAnswer(Some(pixels))));
        assert_eq!(ctx.answer_of(&large), None, "no frame yet: pending");
    }

    #[tokio::test]
    async fn the_wait_for_the_compositor_ends_with_its_socket_and_in_an_error_without_its_directory()
     {
        use std::os::unix::net::UnixListener;
        use tokio::time::timeout;

        let cause = Error::Connection {
            source: "closed".into(),
        };
        let wait_for = |config: &ProtocolsConfig| {
            <Protocols as Service>::retry_when(config, &cause)
                .into_wait()
                .expect("a wait")
        };
        let dir = tempfile::tempdir().expect("a directory");
        let socket = dir.path().join("wayland-test");
        let config = ProtocolsConfig::new(&socket, InputMethodPolicy::Off);
        let mut waiting = wait_for(&config);
        assert!(
            timeout(Duration::from_millis(300), &mut waiting)
                .await
                .is_err(),
            "no socket yet"
        );
        let _listener = UnixListener::bind(&socket).expect("a socket");
        timeout(Duration::from_secs(5), waiting)
            .await
            .expect("resolved")
            .expect("the socket exists");

        // the directory may be made again: an error, so a backoff, not a wait for ever
        let gone =
            ProtocolsConfig::new(dir.path().join("gone/wayland-test"), InputMethodPolicy::Off);
        let result = timeout(Duration::from_secs(5), wait_for(&gone))
            .await
            .expect("ended");
        assert!(result.is_err());

        // the environment doesn't change under a running shell
        let unset = ProtocolsConfig {
            socket: None,
            input_method: Arc::default(),
        };
        assert!(
            timeout(Duration::from_millis(300), wait_for(&unset))
                .await
                .is_err()
        );
    }

    #[test]
    fn what_the_windows_read_is_the_services_demand() {
        let definition = Protocols::definition();
        let mut demanded = Demanded::default();
        demanded.read(CaptureView::WINDOWS);
        let joined = definition.demand(&demanded, &mut |error| panic!("{error}"));
        assert!(joined.reads(CaptureView::WINDOWS));
        assert!(!joined.reads(CompositorView::WORKSPACES));
    }
}
