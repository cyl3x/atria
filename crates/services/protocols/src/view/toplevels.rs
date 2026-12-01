//! The `Toplevels` global: the compositor's windows, and the actions that reach them.

use atria_core::UnavailableReason;
use atria_core::definition::{Action, Project, View};

use crate::ProtocolsState;
use crate::state::{Toplevel, ToplevelId};

/// The windows the compositor lists, on any compositor with `ext-foreign-toplevel-list-v1` or
/// `wlr-foreign-toplevel-management`, from the protocols service.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Toplevels",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has a protocol that lists windows; `availability` is `not-supported` when it has none. The list is empty while it isn't."
)]
pub struct ToplevelsView {
    /// Every window, most recently activated first; windows not activated since the service
    /// started to watch them follow in the order the compositor announced them. The `id`s stay
    /// put.
    #[view(key = id, watched)]
    pub toplevels: Vec<Toplevel>,
}

impl Project<ProtocolsState> for ToplevelsView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        Self {
            toplevels: state.toplevels.toplevels.clone(),
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.toplevels.supported)
    }
}

/// Gives the window `toplevel-id` the keyboard focus, and shows it if it is minimized. Does
/// nothing for a window that isn't `controllable`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Activate {
    /// The window's `id`.
    pub toplevel_id: ToplevelId,
}

/// Asks the window `toplevel-id` to close. Does nothing for a window that isn't `controllable`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Close {
    /// The window's `id`.
    pub toplevel_id: ToplevelId,
}

/// Minimizes the window `toplevel-id`, or restores it. Does nothing for a window that isn't
/// `controllable`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = toplevel_id)]
pub struct SetMinimized {
    /// The window's `id`.
    pub toplevel_id: ToplevelId,
    /// Whether it is to be minimized.
    pub minimized: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ToplevelsState;
    use std::sync::Arc;

    fn window(id: &str) -> Toplevel {
        Toplevel {
            id: ToplevelId(id.into()),
            app_id: "app".into(),
            title: "title".into(),
            output: Some("HEADLESS-1".into()),
            activated: true,
            fullscreen: false,
            maximized: true,
            minimized: false,
            controllable: true,
        }
    }

    fn state(supported: Option<bool>) -> ProtocolsState {
        ProtocolsState {
            toplevels: Arc::new(ToplevelsState {
                supported,
                toplevels: vec![window("a"), window("b")],
            }),
            ..ProtocolsState::default()
        }
    }

    #[test]
    fn the_windows_show_in_the_order_the_state_has_them() {
        let view = ToplevelsView::project(&state(Some(true)), &());
        let ids: Vec<_> = view.toplevels.iter().map(|window| &window.id.0).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn a_compositor_without_the_protocol_narrows_the_availability() {
        assert_eq!(ToplevelsView::unavailable(&state(Some(true))), None);
        assert_eq!(
            ToplevelsView::unavailable(&state(Some(false))),
            Some(UnavailableReason::NotSupported)
        );
        assert_eq!(
            ToplevelsView::unavailable(&state(None)),
            Some(UnavailableReason::Starting)
        );
    }
}
