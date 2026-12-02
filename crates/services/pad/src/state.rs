//! The plain data the pad service publishes: its [`PadState`] snapshot and the [`Event`]s that a
//! snapshot can't carry, button presses.

use atria_core::definition::Shape;

/// What the pad service shows: the controllers, the wheel, and desktop mode.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PadState {
    /// The controllers connected, in the order they came.
    pub controllers: Vec<Controller>,
    /// The layout of the controller connected or pressed last, for button labels; `PlayStation`'s
    /// until one is.
    pub layout: Layout,
    /// The wheel while it's open, with the left stick of the controller that opened it.
    ///
    /// Holding a controller's PS or guide button for 0.4 s opens it; [`CloseWheel`] closes it, and
    /// so do that controller going away and a lock.
    ///
    /// [`CloseWheel`]: crate::CloseWheel
    pub wheel: Option<Stick>,
    /// Desktop mode: the virtual pointer and keyboard the controllers drive.
    pub desktop: Desktop,
    /// Whether the controllers are grabbed now: the shell asked for it and the session isn't
    /// locked.
    pub grabbed: bool,
}

/// A connected game controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Controller {
    /// Its id for this run of the service; a controller connected again gets a new one.
    pub id: ControllerId,
    /// The name its driver gives it, such as `Sony Interactive Entertainment DualSense Wireless
    /// Controller`.
    pub name: String,
    /// Its button labels.
    pub layout: Layout,
}

/// Identifies a [`Controller`] while it's connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ControllerId(pub u64);

/// Whose labels a controller's buttons carry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "PadLayout")]
pub enum Layout {
    /// ×, ○, △, □: Sony's controllers, and any not known to be another.
    #[default]
    #[shape(rename = "playstation")]
    PlayStation,
    /// A, B, Y, X.
    Xbox,
}

/// A stick's position, each axis from -1 to 1: right and down are positive.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Stick {
    /// Left to right.
    pub x: f64,
    /// Up to down.
    pub y: f64,
}

/// Desktop mode's virtual pointer and keyboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Desktop {
    /// Not asked for; no virtual device exists.
    #[default]
    Off,
    /// The virtual pointer and keyboard exist: the left stick points, the right one scrolls, R2
    /// and L2 click, and the D-pad, cross, and circle are keys while they go to the applications.
    On,
    /// Asked for, but the virtual devices couldn't be made, usually because the compositor lacks
    /// the protocols. Placing the pointer anew tries again.
    Failed {
        /// What went wrong, for a config to word.
        reason: DesktopFailure,
        /// The detail, for display.
        detail: String,
    },
}

/// Why desktop mode's virtual devices couldn't be made or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopFailure {
    /// The compositor lacks `zwlr_virtual_pointer_manager_v1`, `zwp_virtual_keyboard_manager_v1`,
    /// or both, or has no seat.
    Unsupported,
    /// Anything else, such as a connection that fails.
    Other,
}

impl Desktop {
    /// Desktop mode failed for `reason`, with `detail` to display.
    pub(crate) fn failed(reason: DesktopFailure, detail: impl std::fmt::Display) -> Self {
        Self::Failed {
            reason,
            detail: detail.to_string(),
        }
    }
}

/// Something that happened on a controller, in the order it happened: what the service tells the
/// windows' handlers ([`events`](crate::events)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A key for the shell's wheel, panels, and menus. With [`KeysTo::Apps`] in desktop mode the
    /// D-pad, cross, and circle go to the applications instead, and L1 and R1 are no key at all:
    /// they stay buttons.
    Key(Key),
    /// A named button went down or up: once each, never repeated.
    Button {
        /// The button.
        button: Button,
        /// Whether it went down.
        pressed: bool,
    },
}

/// A key for the shell, from the D-pad (repeated while held: after 350 ms, then every 80 ms),
/// cross, circle, L1, and R1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "PadKey")]
pub enum Key {
    /// The D-pad.
    Up,
    /// The D-pad.
    Down,
    /// The D-pad.
    Left,
    /// The D-pad.
    Right,
    /// Cross (Xbox's A).
    Confirm,
    /// Circle (Xbox's B).
    Back,
    /// R1.
    Next,
    /// L1.
    Previous,
}

/// A button named by its position on a `PlayStation` controller; the guide, start, select, and
/// stick buttons have the same name on every controller. The left stick pushed far in a
/// direction counts as that D-pad button; the analog triggers of controllers without trigger
/// buttons count as L2 and R2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Shape)]
#[shape(name = "PadButton")]
pub enum Button {
    /// The D-pad, or the left stick.
    Up,
    /// The D-pad, or the left stick.
    Down,
    /// The D-pad, or the left stick.
    Left,
    /// The D-pad, or the left stick.
    Right,
    /// The bottom face button: Xbox's A.
    Cross,
    /// The right face button: Xbox's B.
    Circle,
    /// The top face button: Xbox's Y.
    Triangle,
    /// The left face button: Xbox's X.
    Square,
    /// The left bumper.
    #[shape(rename = "l1")]
    L1,
    /// The right bumper.
    #[shape(rename = "r1")]
    R1,
    /// The left trigger.
    #[shape(rename = "l2")]
    L2,
    /// The right trigger.
    #[shape(rename = "r2")]
    R2,
    /// The PS button, Xbox's guide button. Holding it 0.4 s also opens the wheel.
    Guide,
    /// Options on a `PlayStation` controller, Menu on an Xbox one.
    Start,
    /// Create on a `PlayStation` controller, View on an Xbox one.
    Select,
    /// Pressing the left stick in.
    #[shape(rename = "l3")]
    L3,
    /// Pressing the right stick in.
    #[shape(rename = "r3")]
    R3,
}

/// Where desktop mode sends the D-pad, cross, and circle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KeysTo {
    /// To the shell as [`Event::Key`]s: its wheel, a panel, a menu, or a keyboard is shown.
    #[default]
    Shell,
    /// To the focused window, as arrow keys, Enter, and Escape on the virtual keyboard. Only while
    /// desktop mode is on; otherwise they go to the shell.
    Apps,
}
