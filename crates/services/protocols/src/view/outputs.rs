//! The `Outputs` global: the compositor's outputs, and the staging, testing and applying of
//! changes to them.

use std::time::Duration;

use atria_core::UnavailableReason;
use atria_core::definition::{Action, Length, Project, Shape, View};

use crate::ProtocolsState;
use crate::outputs::OutputChange;
use crate::state::{Head, Mode, ModeId, OutputId, OutputStatus, Transform};

/// One mode of an output.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct OutputMode {
    /// The mode's identifier, `<width>x<height>@<refresh in mHz>`: what `set-mode` takes.
    pub id: String,
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// Vertical refresh rate in Hz; 0 where the mode has no fixed rate.
    pub refresh: f64,
    /// Whether the output prefers this mode.
    pub preferred: bool,
}

/// One output, switched on or not.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct Output {
    /// The output's name, such as `DP-1`; the same as `Screen.name` of a window on it.
    pub id: String,
    /// A description to show a person; empty when the compositor sends none.
    #[shape(
        note = "empty means unknown for the next four: a screen can have no make, and the compositor\n    // doesn't always send one"
    )]
    pub description: String,
    /// The manufacturer; empty when unknown.
    pub make: String,
    /// The model; empty when unknown.
    pub model: String,
    /// The serial number; empty when unknown.
    pub serial: String,
    /// Whether the output is on. The fields below are meaningless while it isn't.
    pub enabled: bool,
    /// The modes the output supports, in the compositor's order. A virtual output may list a
    /// single mode with a refresh of 0, or none.
    pub modes: Vec<OutputMode>,
    /// The `id` of the mode in use.
    #[shape(has_doc = "Whether `current-mode-id` is known: the output is on and has modes.")]
    pub current_mode_id: Option<String>,
    /// The left edge in the compositor's logical pixel space.
    pub x: Length,
    /// The top edge in logical pixels.
    pub y: Length,
    /// Width in logical pixels (after scale and rotation).
    pub width: Length,
    /// Height in logical pixels.
    pub height: Length,
    /// Physical pixels per logical pixel, such as 1.5.
    pub scale: f64,
    /// How the output is rotated and flipped.
    pub transform: Transform,
    /// Whether adaptive sync (variable refresh rate) is on.
    #[shape(has_doc = "Whether `adaptive-sync` is known: the compositor says.")]
    pub adaptive_sync: Option<bool>,
}

/// The outputs (monitors) the compositor has and how they are set up, on any compositor with
/// `wlr-output-management`, from the protocols service.
///
/// Changing outputs is a transaction. `set-…` stages a property of an output and changes nothing
/// on screen; `apply` tests everything staged and applies it at once, and unless `confirm` comes
/// within the timeout given to `apply`, the previous setup is restored. `status` says whether
/// the new setup waits for its confirmation or was taken back; `apply-attempt` and `test-attempt`
/// say how the last `apply` and `test` went. A change works from anywhere, a key binding or
/// `atria msg action` included: no window has to read `outputs`, and staged changes keep the
/// outputs bound until they are applied or discarded.
#[derive(Debug, Clone, PartialEq, View)]
#[view(
    global = "Outputs",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has `wlr-output-management`; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't."
)]
pub struct OutputsView {
    /// Every output, switched on or off, in the order the compositor announced them. The `id`s
    /// stay put.
    #[view(key = id, watched)]
    pub outputs: Vec<Output>,
    /// Whether changes are staged and not yet applied.
    pub staged: bool,
    /// Whether the new setup waits for its confirmation, or was taken back.
    pub status: OutputStatus,
    /// While `status` is `confirming`: when the confirmation runs out, in seconds since the Unix
    /// epoch (`Clock.now`'s unit); 0 otherwise. `Clock.remaining(confirm-end)` counts it down.
    pub confirm_end: f64,
}

impl Default for OutputsView {
    fn default() -> Self {
        Self {
            outputs: Vec::new(),
            staged: false,
            status: OutputStatus::Idle,
            confirm_end: 0.0,
        }
    }
}

impl Project<ProtocolsState> for OutputsView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        let outputs = &state.outputs;
        Self {
            outputs: outputs.heads.iter().map(head).collect(),
            staged: outputs.staged,
            status: outputs.status,
            confirm_end: outputs.confirm_end,
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.outputs.supported)
    }
}

fn mode(mode: &Mode) -> OutputMode {
    OutputMode {
        id: mode.id.0.clone(),
        width: mode.width,
        height: mode.height,
        refresh: f64::from(mode.refresh_mhz) / 1000.0,
        preferred: mode.preferred,
    }
}

fn head(head: &Head) -> Output {
    Output {
        id: head.id.0.clone(),
        description: head.description.clone(),
        make: head.make.clone(),
        model: head.model.clone(),
        serial: head.serial.clone(),
        enabled: head.enabled,
        modes: head.modes.iter().map(mode).collect(),
        current_mode_id: head.current_mode.as_ref().map(|mode| mode.0.clone()),
        x: head.x.into(),
        y: head.y.into(),
        width: head.width.into(),
        height: head.height.into(),
        scale: head.scale,
        transform: head.transform,
        adaptive_sync: head.adaptive_sync,
    }
}

/// Stages turning the output `output-id` on or off. At least one output has to stay on.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct SetEnabled {
    /// The output's `id`.
    pub output_id: OutputId,
    /// Whether it is on.
    pub enabled: bool,
}

/// Stages the mode `mode-id` (`OutputMode.id`) of the output `output-id`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct SetMode {
    /// The output's `id`.
    pub output_id: OutputId,
    /// The mode's `id`.
    pub mode_id: ModeId,
}

/// Stages the scale of the output `output-id`, above 0.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct SetScale {
    /// The output's `id`.
    pub output_id: OutputId,
    /// The scale.
    pub scale: f64,
}

/// Stages rotating or flipping the output `output-id`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct SetTransform {
    /// The output's `id`.
    pub output_id: OutputId,
    /// The rotation and flip.
    pub transform: Transform,
}

/// Stages moving the top-left corner of the output `output-id` to `x` and `y`, in logical pixels.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct SetPosition {
    /// The output's `id`.
    pub output_id: OutputId,
    /// The left edge.
    pub x: Length,
    /// The top edge.
    pub y: Length,
}

/// Stages adaptive sync of the output `output-id` on or off.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct SetAdaptiveSync {
    /// The output's `id`.
    pub output_id: OutputId,
    /// Whether it is on.
    pub enabled: bool,
}

/// Asks the compositor whether it would take the staged changes, without applying them. Its
/// attempt (`test-attempt`) is `busy` until the compositor answers, then `done` if it would take
/// them, or `failed`: `refused`, `outdated` (the outputs changed meanwhile: try again), `invalid`
/// (nothing staged, an unknown output or mode, a scale of 0 or less, no output left on),
/// `not-allowed` (a `test` or an `apply` is out, or waits for its confirmation).
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, target = none, attempt)]
pub struct Test;

/// Tests the staged changes and applies them as one transaction.
///
/// With a `confirm-within` above 0 the new setup is taken back unless `confirm` is called within
/// it; 0 keeps it at once. Its attempt (`apply-attempt`) is `busy` until the new setup is in
/// effect, then `done` (`status` is `confirming` while it waits for the confirmation), or
/// `failed` as `test-attempt` is, with `not-allowed` while an earlier `test` or `apply` is out or
/// waits for its confirmation. One sent while the service is unavailable fails `unavailable` at
/// once.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, no_wait, target = none, attempt)]
pub struct Apply {
    /// How long the new setup has to be confirmed; 0 keeps it at once.
    pub confirm_within: Duration,
}

/// Keeps the new setup that waits for its confirmation.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Confirm;

/// Takes the new setup that waits for its confirmation back, now.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Revert;

/// Drops the staged changes.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Discard;

impl SetEnabled {
    pub(crate) fn staged(self) -> (OutputId, OutputChange) {
        (self.output_id, OutputChange::Enabled(self.enabled))
    }
}

impl SetMode {
    pub(crate) fn staged(self) -> (OutputId, OutputChange) {
        (self.output_id, OutputChange::Mode(self.mode_id))
    }
}

impl SetScale {
    pub(crate) fn staged(self) -> (OutputId, OutputChange) {
        (self.output_id, OutputChange::Scale(self.scale))
    }
}

impl SetTransform {
    pub(crate) fn staged(self) -> (OutputId, OutputChange) {
        (self.output_id, OutputChange::Transform(self.transform))
    }
}

impl SetPosition {
    pub(crate) fn staged(self) -> (OutputId, OutputChange) {
        (
            self.output_id,
            OutputChange::Position {
                x: self.x.rounded(),
                y: self.y.rounded(),
            },
        )
    }
}

impl SetAdaptiveSync {
    pub(crate) fn staged(self) -> (OutputId, OutputChange) {
        (self.output_id, OutputChange::AdaptiveSync(self.enabled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fractional_position_is_staged_at_the_nearest_whole_pixel() {
        let staged = SetPosition {
            output_id: OutputId("DP-1".into()),
            x: Length(100.6),
            y: Length(-0.4),
        }
        .staged();
        assert_eq!(
            staged,
            (
                OutputId("DP-1".into()),
                OutputChange::Position { x: 101, y: 0 }
            )
        );
    }
}
