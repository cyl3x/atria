//! The published states: windows, workspaces and idle timeouts, as plain data.

use std::sync::Arc;
use std::time::Duration;

use atria_core::definition::{Shape, Value, failure_reason};

use crate::gamma::Tint;

/// A window's identifier: `ext-foreign-toplevel-list-v1`'s, unique and unchanged while the window
/// exists. Where the compositor has only `wlr-foreign-toplevel-management` it is made up by the
/// service (`wlr-` and a number) and stays unique for the connection's life.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Shape)]
#[shape(transparent)]
pub struct ToplevelId(pub String);

/// A workspace's identifier: `ext-workspace-v1`'s `id`, which the compositor keeps across
/// sessions, or its name where the compositor sends none.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Shape)]
#[shape(transparent)]
pub struct WorkspaceId(pub String);

/// One window.
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the library's Toplevel field by field"
)]
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct Toplevel {
    /// The window's identifier: unchanged while the window exists, never reused. Not sway's
    /// container id (that is `SwayWindow.id`).
    pub id: ToplevelId,
    /// The application's id; empty when the window has none.
    pub app_id: String,
    /// Its title.
    pub title: String,
    /// The name of the output the window is on, such as `HDMI-A-1`.
    #[shape(
        has_doc = "Whether `output` is known. Only compositors with `wlr-foreign-toplevel-management` say."
    )]
    pub output: Option<String>,
    /// Whether the window has the keyboard focus.
    pub activated: bool,
    /// Whether it is fullscreen.
    pub fullscreen: bool,
    /// Whether it is maximized.
    pub maximized: bool,
    /// Whether it is minimized.
    pub minimized: bool,
    /// Whether the actions reach the window. False where the compositor only lists windows, and
    /// for a window it lists before it offers control; the state fields stay at false then.
    pub controllable: bool,
}

/// The windows protocols list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToplevelsState {
    /// Whether the compositor has a protocol that lists windows, once the service has read its globals; `None`
    /// before that, or while it can't connect.
    pub supported: Option<bool>,
    /// The windows, most recently activated first. Windows never activated since the service
    /// began to watch them follow, in the order the compositor announced them.
    pub toplevels: Vec<Toplevel>,
}

/// One workspace.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct Workspace {
    /// The workspace's identifier: the compositor's own, or its name where it sends none.
    pub id: WorkspaceId,
    /// Its name.
    pub name: String,
    /// The name of the first output of the workspace's group, such as `HDMI-A-1`.
    #[shape(
        has_doc = "Whether `output` is known: the workspace belongs to a group that has an output."
    )]
    pub output: Option<String>,
    /// Whether the workspace is the one shown (on its output, where each has its own).
    pub active: bool,
    /// Whether something in the workspace asks for attention.
    pub urgent: bool,
    /// Whether the compositor leaves the workspace out of its own workspace UI.
    pub hidden: bool,
}

/// The workspaces `ext-workspace-v1` lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspacesState {
    /// Whether the compositor has `ext-workspace-v1`, once the service has read its globals;
    /// `None` before that, or while it can't connect.
    pub supported: Option<bool>,
    /// The workspaces in the order the compositor announced them, which is not sorted.
    pub workspaces: Vec<Workspace>,
}

/// One idle timeout a window asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleTimeout {
    /// How long without keyboard or pointer input, and without anything inhibiting idle (a video
    /// playing), before the compositor calls the user idle.
    pub timeout: Duration,
    /// Whether the compositor called the user idle after `timeout` and hasn't said they are back.
    pub idle: bool,
}

/// The idle timeouts being watched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdleState {
    /// Whether the compositor has `ext-idle-notify-v1` and a seat to watch, once the service has read its globals;
    /// `None` before that, or while it can't connect.
    pub supported: Option<bool>,
    /// One per timeout wanted, shortest first.
    pub timeouts: Vec<IdleTimeout>,
}

/// The gamma tables of the outputs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GammaState {
    /// Whether the compositor has `wlr-gamma-control-unstable-v1`, once the service has read its globals; `None`
    /// before that, or while it can't connect.
    pub supported: Option<bool>,
    /// Every output, in name order, with the tint it has now.
    pub outputs: Vec<GammaOutput>,
    /// Whether a `GammaLease` holds the tint of every output without one of its own.
    pub leased: bool,
}

/// An output's gamma table.
#[derive(Debug, Clone, PartialEq)]
pub struct GammaOutput {
    /// Which output.
    pub id: OutputId,
    /// Whether the service holds the output's gamma control with a tint on it. `false` for an
    /// output without a tint, and for one whose control another client took: the compositor
    /// lets one client hold it.
    pub active: bool,
    /// The tint on the output; [`Tint::NEUTRAL`] while it isn't `active`.
    pub tint: Tint,
}

/// An output's name, such as `DP-1`: unique among the outputs present, and the same for the same
/// hardware across sessions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Shape)]
#[shape(transparent)]
pub struct OutputId(pub String);

/// A mode of an output, by `<width>x<height>@<refresh in mHz>`: the same text for the same mode
/// while the output exists.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Shape)]
#[shape(transparent)]
pub struct ModeId(pub String);

/// How an output is rotated and flipped, as `wl_output.transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "OutputTransform")]
pub enum Transform {
    /// Not rotated, not flipped.
    Normal,
    /// Rotated 90 degrees counter-clockwise.
    Rotated90,
    /// Rotated 180 degrees.
    Rotated180,
    /// Rotated 270 degrees counter-clockwise.
    Rotated270,
    /// Flipped around the vertical axis.
    Flipped,
    /// Flipped, then rotated 90 degrees counter-clockwise.
    Flipped90,
    /// Flipped, then rotated 180 degrees.
    Flipped180,
    /// Flipped, then rotated 270 degrees counter-clockwise.
    Flipped270,
}

impl Transform {
    /// Whether width and height trade places.
    pub(crate) fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotated90 | Self::Rotated270 | Self::Flipped90 | Self::Flipped270
        )
    }
}

/// One mode of an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mode {
    /// The mode's identifier.
    pub id: ModeId,
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// Vertical refresh rate in millihertz; 0 where the mode has no fixed rate.
    pub refresh_mhz: u32,
    /// Whether the output prefers this mode.
    pub preferred: bool,
}

/// One output, enabled or not.
#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    /// The output's name.
    pub id: OutputId,
    /// A description to show a person, such as `Foocorp 11"`; empty when the compositor sends none.
    pub description: String,
    /// The manufacturer; empty when unknown.
    pub make: String,
    /// The model; empty when unknown.
    pub model: String,
    /// The serial number; empty when unknown.
    pub serial: String,
    /// Whether the output is on. The rest is meaningless while it isn't.
    pub enabled: bool,
    /// The modes the output supports, in the compositor's order; empty for virtual outputs.
    pub modes: Vec<Mode>,
    /// The mode in use; `None` while disabled, and for an output without modes.
    pub current_mode: Option<ModeId>,
    /// The left edge in the compositor's logical space.
    pub x: i32,
    /// The top edge in the compositor's logical space.
    pub y: i32,
    /// Width in logical pixels: `xdg-output`'s, or the mode's over the scale after the rotation.
    pub width: u32,
    /// Height in logical pixels, likewise.
    pub height: u32,
    /// Physical pixels per logical pixel.
    pub scale: f64,
    /// The rotation and flip.
    pub transform: Transform,
    /// Whether adaptive sync (variable refresh rate) is on; `None` where the compositor doesn't say.
    pub adaptive_sync: Option<bool>,
}

/// Whether changes to the outputs are in effect and wait to be confirmed, or were taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
pub enum OutputStatus {
    /// No change waits for a confirmation.
    Idle,
    /// The changes are in effect and revert unless `confirm` is called in time; `confirm-timeout`
    /// is the time `apply` gave.
    Confirming,
    /// The changes were taken back, because they weren't confirmed in time or `revert` was called,
    /// and the outputs are as they were. It stays until the next `apply`.
    Reverted,
}

/// Why `Outputs.test-attempt` or `Outputs.apply-attempt` has failed.
#[failure_reason(
    failed = "It didn't work, and the service doesn't say why.",
    unavailable = "The service isn't running, or went away meanwhile.",
    not_allowed = "A test or an apply is out, or the changes of an earlier `apply` wait for their confirmation: wait for the end of that, or `confirm` or `revert` it.",
    invalid = "The request was wrong: nothing staged, an unknown output or mode, a scale of 0 or less, or no output left on."
)]
pub enum OutputFailureReason {
    /// The compositor refused the changes, or failed to apply them.
    Refused,
    /// The outputs changed while the transaction ran: try again.
    Outdated,
}

/// The outputs `wlr-output-management` lists, with `xdg-output`'s logical sizes.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputsState {
    /// Whether the compositor has `wlr-output-management`, once the service has read its globals;
    /// `None` before that, or while it can't connect.
    pub supported: Option<bool>,
    /// Every output, in the order the compositor announced them.
    pub heads: Vec<Head>,
    /// Whether changes are staged and not yet applied.
    pub staged: bool,
    /// Whether changes wait for their confirmation, or were taken back.
    pub status: OutputStatus,
    /// While [`Confirming`](OutputStatus::Confirming): how long the confirmation was given.
    pub confirm_timeout: Duration,
}

impl Default for OutputsState {
    fn default() -> Self {
        Self {
            supported: None,
            heads: Vec::new(),
            staged: false,
            status: OutputStatus::Idle,
            confirm_timeout: Duration::ZERO,
        }
    }
}

/// Text from the clipboard. Its `Debug` leaves the contents out, so a state or an action that is
/// logged never carries what the user copied.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Text(pub Arc<str>);

impl Shape for Text {
    fn slint_type() -> std::borrow::Cow<'static, str> {
        String::slint_type()
    }

    fn to_value(&self) -> Value {
        Value::String(self.0.to_string())
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_str().map(|text| Self(text.into()))
    }
}

/// The formats a clipboard owner offers, shared by every state that carries them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mimes(pub Arc<[String]>);

impl From<Vec<String>> for Mimes {
    fn from(mimes: Vec<String>) -> Self {
        Self(mimes.into())
    }
}

impl Shape for Mimes {
    fn slint_type() -> std::borrow::Cow<'static, str> {
        <Vec<String>>::slint_type()
    }

    fn to_value(&self) -> Value {
        Value::List(self.0.iter().map(String::to_value).collect())
    }

    fn from_value(value: &Value) -> Option<Self> {
        <Vec<String>>::from_value(value).map(|mimes| Self(mimes.into()))
    }
}

impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Text(<{} bytes>)", self.0.len())
    }
}

/// A history entry's identifier: unique for the connection's life, never reused. History lives
/// in memory only, so it restarts with every connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Shape)]
#[shape(transparent)]
pub struct EntryId(pub u64);

/// What a selection is, by the formats it offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
pub enum ClipboardKind {
    /// Offers a plain text format, which was read.
    Text,
    /// Offers an image and no text: only its size was read.
    Image,
    /// Offers neither, files for example: nothing was read.
    Other,
    /// Marked secret by a password manager (`x-kde-passwordManagerHint`): not read, not kept.
    Secret,
}

/// The current selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// What it is.
    pub kind: ClipboardKind,
    /// The formats the owner offers, in the owner's order.
    pub mime_types: Mimes,
    /// The text of a [`Text`](ClipboardKind::Text) selection once it has been read; `None` while
    /// the owner hasn't answered, and for text over the limit (4 MiB) or unreadable.
    pub text: Option<Text>,
    /// The size in bytes: of the text, or of an image once counted; `None` before, and for
    /// [`Other`](ClipboardKind::Other) and [`Secret`](ClipboardKind::Secret).
    pub size: Option<u64>,
}

/// One entry of the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    /// The entry's identifier.
    pub id: EntryId,
    /// Whether the entry is pinned: it stays when the quota evicts and when the history is cleared.
    pub pinned: bool,
    /// When it was last copied, in seconds since the epoch.
    pub time: u64,
    /// What it is; never [`Secret`](ClipboardKind::Secret), which isn't kept.
    pub kind: ClipboardKind,
    /// The formats offered.
    pub mime_types: Mimes,
    /// The text of a [`Text`](ClipboardKind::Text) entry; empty for the others, which keep only
    /// formats and size.
    pub text: Text,
    /// The size in bytes.
    pub size: u64,
}

/// The clipboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipboardState {
    /// Whether the compositor has `ext-data-control-v1` or `wlr-data-control-unstable-v1` and a
    /// seat, once the service has read its globals; `None` before
    /// that, or while it can't connect.
    pub supported: Option<bool>,
    /// The selection; `None` while nothing is selected.
    pub selection: Option<Selection>,
    /// The history, newest copy first; empty unless the history is wanted.
    pub history: Vec<ClipboardEntry>,
}

/// Something the compositor can capture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CaptureTarget {
    /// All of an output, by its name.
    Output(OutputId),
    /// One window, by the identifier [`Toplevels`](crate::ToplevelsState) lists. Needs
    /// `ext-foreign-toplevel-list-v1`, so the windows must be wanted too.
    Toplevel(ToplevelId),
}

/// A rectangle of pixels in the still, from its top left corner; the still's pixels, not
/// logical ones: at scale 2, twice the output's logical size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "CaptureRegion")]
pub struct Region {
    /// The distance from the still's left edge, in the still's pixels.
    pub x: u32,
    /// The distance from the still's top edge, in the still's pixels.
    pub y: u32,
    /// The width, in the still's pixels.
    pub width: u32,
    /// The height, in the still's pixels.
    pub height: u32,
}

/// The latest scaled frame of one target. Its `Debug` leaves the pixels out.
#[derive(Clone, PartialEq)]
pub struct Shot {
    /// What it shows.
    pub target: CaptureTarget,
    /// The frame, scaled to fit the wanted size; `None` until the first one arrives.
    pub pixels: Option<atria_core::Pixels>,
    /// The width of the source, in pixels; 0 until the first frame.
    pub source_width: u32,
    /// The height of the source, in pixels; 0 until the first frame.
    pub source_height: u32,
}

impl Shot {
    /// The row of a target whose first frame hasn't arrived.
    #[must_use]
    pub fn waiting(target: CaptureTarget) -> Self {
        Self {
            target,
            pixels: None,
            source_width: 0,
            source_height: 0,
        }
    }
}

impl std::fmt::Debug for Shot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Shot({:?}, {:?})",
            self.target,
            self.pixels
                .as_ref()
                .map(|pixels| (pixels.width(), pixels.height()))
        )
    }
}

/// Whether there is a still.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StillStatus {
    /// There is no still: nothing was captured yet, or the still was discarded.
    #[default]
    Idle,
    /// The still is there.
    Ready,
}

/// Why `Capture.capture-attempt`, `save-attempt` or `copy-attempt` has failed.
#[failure_reason(
    failed = "It didn't work, and the service doesn't say why: a capture dropped before it came.",
    unavailable = "The service isn't running, or went away meanwhile.",
    not_found = "The output or window to capture isn't there, or went away meanwhile.",
    timed_out = "The compositor didn't answer in time."
)]
pub enum CaptureFailureReason {
    /// The compositor or the frame can't do it: no capture protocol for the target, no readable
    /// format, no memory for the frame.
    NotSupported,
    /// The compositor failed the capture.
    Compositor,
    /// The file couldn't be written, the picture couldn't be encoded, or the clipboard couldn't
    /// take it.
    Write,
    /// There is no still to save or copy yet, or a newer one is on its way.
    NotReady,
}

/// The screen as captured.
///
/// Pixels never leave memory but where an action says: the state has no serde derives, its
/// `Debug` prints sizes and not pixels, and nothing is captured while nothing asks for it.
#[derive(Clone, PartialEq)]
pub struct CaptureState {
    /// Whether the compositor has a capture protocol, once the service has read its globals;
    /// `None` before that, or while it can't connect.
    pub supported: Option<bool>,
    /// Whether windows can be captured: `ext-image-copy-capture-v1` is there, which only a
    /// recent compositor has.
    pub toplevels_supported: bool,
    /// One row for each wanted target that exists, in the order wanted, with its latest frame once it
    /// has one.
    pub previews: Vec<Shot>,
    /// The still, at the full resolution of its source; `None` until captured.
    pub still: Option<atria_core::Pixels>,
    /// Whether there is a still.
    pub status: StillStatus,
    /// The file the still was last saved to; `None` until it was.
    pub saved: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for CaptureState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureState")
            .field("supported", &self.supported)
            .field("toplevels_supported", &self.toplevels_supported)
            .field("previews", &self.previews)
            .field(
                "still",
                &self
                    .still
                    .as_ref()
                    .map(|pixels| (pixels.width(), pixels.height())),
            )
            .field("status", &self.status)
            .field("saved", &self.saved)
            .finish()
    }
}

impl Default for CaptureState {
    fn default() -> Self {
        Self {
            supported: None,
            toplevels_supported: false,
            previews: Vec::new(),
            still: None,
            status: StillStatus::Idle,
            saved: None,
        }
    }
}

/// What a text field says it wants to be filled with (`zwp_text_input_v3`'s content purpose).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Shape)]
#[shape(name = "InputMethodPurpose")]
pub enum InputPurpose {
    /// Free-form text.
    #[default]
    Normal,
    /// Letters only.
    Alpha,
    /// Digits only.
    Digits,
    /// A number, possibly with a sign and a decimal separator.
    Number,
    /// A phone number.
    Phone,
    /// A URL.
    Url,
    /// An email address.
    Email,
    /// A person's name.
    Name,
    /// A password: the field's text is hidden, and its surrounding text is never shown here.
    Password,
    /// A PIN: digits that are hidden, treated as a password.
    Pin,
    /// A date.
    Date,
    /// A time.
    Time,
    /// A date and a time.
    Datetime,
    /// A terminal, where text isn't composed.
    Terminal,
}

/// Why the input method does or doesn't work, as far as the shell knows: the global's
/// availability says all of it but `NoTouch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMethodStatus {
    /// Nothing places an `InputMethodKeyboard` yet, or the compositor hasn't answered.
    #[default]
    Starting,
    /// The shell wasn't started with typing into other clients allowed (the default).
    Off,
    /// Allowed after the first touch, and the seat has no touch device.
    NoTouch,
    /// The compositor has no `zwp_input_method_v2`.
    Unsupported,
    /// Another input method holds the seat: the compositor sent `unavailable`.
    Taken,
    /// Bound.
    Ready,
}

/// The text field of another client that has the keyboard, if it wants text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputMethodState {
    /// Whether the input method is bound, and if not why.
    pub status: InputMethodStatus,
    /// Whether a text field of another client wants input.
    pub active: bool,
    /// What the field wants to be filled with.
    pub purpose: InputPurpose,
    /// The text around the cursor, as the client sent it; empty for a password, a PIN or a field
    /// that asks for its text to be hidden or kept sensitive. Its `Debug` leaves the contents out.
    pub surrounding: Text,
    /// The cursor's offset in `surrounding`, in bytes; 0 while there is no surrounding text.
    pub cursor: u32,
}

impl InputMethodState {
    /// What shows while nothing is bound: why, if the policy already says it can't be.
    #[must_use]
    pub fn resting(policy: crate::InputMethodPolicy) -> Self {
        Self {
            status: if policy == crate::InputMethodPolicy::Off {
                InputMethodStatus::Off
            } else {
                InputMethodStatus::Starting
            },
            ..Self::default()
        }
    }
}

/// What the service publishes: the state of each of its globals. A change of one part shares the
/// others with the state it replaces, so a window of another global sees nothing change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProtocolsState {
    /// The windows.
    pub toplevels: Arc<ToplevelsState>,
    /// The workspaces.
    pub workspaces: Arc<WorkspacesState>,
    /// The idle timeouts.
    pub idle: Arc<IdleState>,
    /// The outputs.
    pub outputs: Arc<OutputsState>,
    /// The clipboard.
    pub clipboard: Arc<ClipboardState>,
    /// The still and what became of it.
    pub capture: Arc<CaptureState>,
    /// The gamma tables.
    pub gamma: Arc<GammaState>,
    /// The text field of another client that wants input.
    pub input_method: Arc<InputMethodState>,
}
