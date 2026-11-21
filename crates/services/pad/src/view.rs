//! What the `Pad` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`PadState`] onto them, its actions and its activities.

use atria_core::actor::Failure;
use atria_core::definition::{Action, Activity, Project, Shape, View, failure_reason};

use crate::{Controller, Desktop, DesktopFailure, Layout, PadState};

/// Desktop mode's state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum PadDesktop {
    /// No `PadPointer` is placed.
    #[default]
    Off,
    /// The virtual pointer and keyboard exist: the left stick points, the right one scrolls, R2 and
    /// L2 click, and the D-pad, cross, and circle are keys for the focused application while no
    /// counting window places `PadKeysToShell`.
    On,
    /// A `PadPointer` is placed, but the virtual devices couldn't be made or were lost, usually
    /// because the compositor lacks the protocols; `desktop-failure` says why. Placing the
    /// element again tries again.
    Failed,
}

/// Why desktop mode failed.
#[failure_reason(
    failed = "Anything else, such as a connection that fails.",
    unavailable = "The service isn't running, or went away."
)]
pub enum PadFailureReason {
    /// The compositor lacks the virtual pointer protocol (`zwlr_virtual_pointer_v1`), the virtual
    /// keyboard protocol (`zwp_virtual_keyboard_v1`), or both.
    NotSupported,
}

/// A connected game controller.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct PadController {
    /// Its id for this run of the service; a controller connected again gets a new one.
    pub id: u32,
    /// The name its driver gives it, such as `Sony Interactive Entertainment DualSense Wireless
    /// Controller`.
    pub name: String,
    /// Whose labels its buttons carry.
    pub layout: Layout,
}

/// Game controllers, from the pad service on evdev: which are connected, the shell's wheel, and
/// desktop mode's virtual pointer and keyboard. A loaded window that references `Pad`, or declares
/// one of its handlers, starts the service, which reads the controllers from then on.
///
/// A global can't be implemented by a config, so the controllers' presses reach it as handlers its
/// windows declare, which the runtime calls like IPC handlers, once in every kind of window that
/// declares one, on the output with the focus for a per-output kind.
///
/// `pad-key-pressed` is a key for the shell's wheel, panels, and menus: `up`, `down`, `left`, `right` (the
/// D-pad, repeated while held), `confirm` (cross, Xbox's A), `back` (circle, B), `next` (R1), and
/// `prev` (L1). In desktop mode the D-pad, confirm, and back go to the focused application as
/// arrow keys, Return, and Escape instead, and `next` and `prev` are no key at all (`pad-button-changed`
/// still reports `l1` and `r1`), unless a counting window places `PadKeysToShell`. A window with
/// the keyboard that doesn't declare `pad-key-pressed` gets the keys it does receive as key presses
/// (arrows, Return, Escape, Tab, Shift+Tab: `Keyboard.send`), so a panel handles the D-pad and the
/// keyboard in one `key-pressed`; one that declares `pad-key-pressed` gets the call, as every window that
/// declares it does. A handler declared `-> EventResult` takes the key by returning
/// `EventResult.accept`: it isn't sent as a key press to the window with the keyboard then, which
/// is how a window that shows keys of its own (an on-screen keyboard) keeps the D-pad from moving
/// the text field too; `reject` and a handler with no return type leave it to reach that window.
/// `pad-button-changed` is a named button going down and up, once each: `up`, `down`, `left`, `right`,
/// `cross`, `circle`, `triangle`, `square`, `l1`, `r1`, `l2`, `r2`, `guide`, `start`, `select`,
/// `l3` (the left stick pressed in), and `r3`; the first twelve are named by their position on a
/// `PlayStation` controller. `guide` is also what opens the wheel when held 0.4 s, and is
/// reported on its own press and release either way. `pad-wheel-changed(true)` is the wheel opening,
/// `pad-wheel-changed(false)` its closing, which `close-wheel`, its controller going away, or the service
/// stopping causes.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Pad",
    availability,
    available_doc = "Whether the pad service runs and can see the controllers' device directory."
)]
pub struct PadView {
    /// The controllers connected, keyed by `id`, in the order they came.
    #[view(key = id)]
    pub controllers: Vec<PadController>,
    /// The layout of the controller connected or pressed last, for button labels.
    pub layout: Layout,
    /// Whether the wheel is open: a controller's PS or guide button was held for 0.4 s, and
    /// `close-wheel` hasn't been called since.
    pub wheel_open: bool,
    /// The left stick of the controller that opened the wheel, from -1 (left) to 1 (right); 0 while
    /// the wheel is closed.
    pub stick_x: f64,
    /// The same stick from -1 (up) to 1 (down).
    pub stick_y: f64,
    /// Desktop mode's state.
    pub desktop: PadDesktop,
    /// Why desktop mode failed; meaningful while `has-desktop-failure`.
    #[view(has_doc = "Whether `desktop-failure` says why; true while `desktop` is `failed`.")]
    pub desktop_failure: Option<Failure<PadFailureReason>>,
}

impl Project<PadState> for PadView {
    fn project(state: &PadState, (): &()) -> Self {
        let stick = state.wheel.unwrap_or_default();
        Self {
            controllers: state.controllers.iter().map(controller).collect(),
            layout: state.layout,
            wheel_open: state.wheel.is_some(),
            stick_x: stick.x,
            stick_y: stick.y,
            desktop: match state.desktop {
                Desktop::Off => PadDesktop::Off,
                Desktop::On => PadDesktop::On,
                Desktop::Failed { .. } => PadDesktop::Failed,
            },
            desktop_failure: match &state.desktop {
                Desktop::Failed { reason, detail } => Some(Failure::new(
                    match reason {
                        DesktopFailure::Unsupported => PadFailureReason::NotSupported,
                        DesktopFailure::Other => PadFailureReason::Failed,
                    },
                    detail.clone(),
                )),
                Desktop::Off | Desktop::On => None,
            },
        }
    }
}

/// Takes the controllers exclusively while the shell shows something they drive, so that a game
/// reading the controller's input device doesn't get the same presses; `false` gives them back.
/// Programs that read the controller's raw HID reports, such as Steam Input or SDL's HIDAPI
/// drivers, still get them. A controller another program grabbed already stays with it, and a
/// grab that fails is logged. While the session is locked nothing is grabbed.
#[derive(Debug, Clone, Copy, Action)]
#[action(setter, target = none)]
pub struct SetGrabbed {
    /// Whether to take them.
    pub grabbed: bool,
}

/// The shell closed the wheel: the stick is no longer followed, and the next long press opens
/// it again.
#[derive(Debug, Action)]
#[action(command)]
pub struct CloseWheel;

/// Desktop mode while it exists: a virtual pointer and keyboard the controllers drive. The left
/// stick points, the right one scrolls, R2 and L2 click, and the D-pad, cross, and circle are keys
/// for the focused application unless a counting window places `PadKeysToShell`. `Pad.desktop`
/// shows whether the devices exist. It ends while the session is locked and returns with the
/// unlock.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct PadPointer;

/// Sends the D-pad, cross, and circle to the shell as `pad-key-pressed` while it exists, instead of to the
/// focused application as arrow keys, Enter, and Escape. Place it where something the pad drives is
/// shown (a wheel, a panel, a menu, an on-screen keyboard): it counts only while that window is
/// shown. It matters only while a `PadPointer` is placed.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
pub struct PadKeysToShell;

fn controller(controller: &Controller) -> PadController {
    PadController {
        // ids count controllers connected: far below what an f64 holds exactly
        id: u32::try_from(controller.id.0).unwrap_or(u32::MAX),
        name: controller.name.clone(),
        layout: controller.layout,
    }
}

#[cfg(test)]
mod tests {
    use crate::{ControllerId, Stick};

    use super::*;

    fn state(desktop: Desktop) -> PadState {
        PadState {
            controllers: vec![Controller {
                id: ControllerId(3),
                name: "Pad".into(),
                layout: Layout::Xbox,
            }],
            layout: Layout::Xbox,
            wheel: Some(Stick { x: 0.5, y: -1.0 }),
            desktop,
            grabbed: true,
        }
    }

    #[test]
    fn the_state_is_shown() {
        assert_eq!(
            PadView::project(
                &state(Desktop::Failed {
                    reason: DesktopFailure::Unsupported,
                    detail: "no virtual pointer".into()
                }),
                &()
            ),
            PadView {
                controllers: vec![PadController {
                    id: 3,
                    name: "Pad".into(),
                    layout: Layout::Xbox,
                }],
                layout: Layout::Xbox,
                wheel_open: true,
                stick_x: 0.5,
                stick_y: -1.0,
                desktop: PadDesktop::Failed,
                desktop_failure: Some(Failure::new(
                    PadFailureReason::NotSupported,
                    "no virtual pointer"
                )),
            }
        );
        let on = PadView::project(&state(Desktop::On), &());
        assert_eq!((on.desktop, on.desktop_failure), (PadDesktop::On, None));
        let off = PadView::project(&state(Desktop::Off), &());
        assert_eq!((off.desktop, off.desktop_failure), (PadDesktop::Off, None));
    }
}
