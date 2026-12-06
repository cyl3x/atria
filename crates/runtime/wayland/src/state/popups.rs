use super::{Role, State, Surface, sctk_keyboard};
use crate::{
    popup::{self, Opened, Placement},
    window::{self, LayerWindow},
};
use smithay_client_toolkit::shell::{
    WaylandSurface,
    xdg::{
        XdgPositioner, XdgSurface,
        popup::{Popup as PopupSurface, PopupConfigure, PopupHandler},
    },
};
use std::{mem, rc::Weak};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    protocol::{wl_seat::WlSeat, wl_surface::WlSurface},
};

/// Which popups `State::close_popups` removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PopupsToClose {
    All,
    /// Those holding an `xdg_popup.grab`.
    Grabbing,
    /// Those holding a grab that don't descend from this layer surface: the ones of a surface
    /// that takes the keyboard belong to it, and their grab keeps the keys inside that window.
    GrabbingOutside(WlSurface),
}

/// A popup's grab and initial commit go out together, one turn of the loop after its creation
/// (`start_popups`). The layer surface that opened it turns exclusive in reaction to the popup
/// opening: its placement reaches the platform in the turn after (Slint's change handler, the
/// runtime's command channel, `set_layer`), and a grab that reached the compositor first would
/// keep it from handing that layer the keyboard (wlroots' popup keyboard grab swallows the
/// handover). The grab has to come before the initial commit all the same: wlroots 0.17 (sway
/// 1.9) answers a later one with the fatal `invalid_grab` error.
pub(super) enum PopupStart {
    Created(Option<(WlSeat, u32)>),
    Waited(Option<(WlSeat, u32)>),
    Started,
}

/// A popup due to start now, with the grab it requests if it takes one.
struct Due(Option<(WlSeat, u32)>);

impl PopupStart {
    /// Called at the end of each turn's requests: `Due` once the popup has waited a turn, `None`
    /// before that and after it started.
    fn advance(&mut self) -> Option<Due> {
        match mem::replace(self, Self::Started) {
            Self::Created(grab) => {
                *self = Self::Waited(grab);
                None
            }
            Self::Waited(grab) => Some(Due(grab)),
            Self::Started => None,
        }
    }
}

pub(super) struct PopupRole {
    pub(super) popup: PopupSurface,
    /// The surface it opens from: a layer surface, or the popup it's nested in.
    pub(super) parent: WlSurface,
    /// The placement last asked for.
    placement: Placement,
    /// The placement the compositor has: `placement` differs from it while the popup waits for
    /// its start, which may not send `xdg_popup.reposition` before the initial commit (wlroots
    /// asserts the surface is initialized and aborts the compositor).
    sent: Placement,
    /// Whether it holds an explicit grab; only such a popup's popups may grab too.
    grabbing: bool,
    /// Whether the grab and the initial commit still wait.
    pub(super) start: PopupStart,
    pub(super) tooltip: bool,
}

/// The seat and the serial of the last button press, key press or touch down that a popup grabs
/// with, so the compositor dismisses it on a click or a tap outside the shell's surfaces. `None`
/// for a popup that takes no grab: one that doesn't close on clicks, a tooltip, one whose parent
/// has none, or one with no seat or press yet.
fn popup_grab<S>(
    seat: Option<S>,
    last_press: Option<u32>,
    may_grab: bool,
    dismissable: bool,
    tooltip: bool,
) -> Option<(S, u32)> {
    match (seat, last_press) {
        (Some(seat), Some(serial)) if may_grab && dismissable && !tooltip => Some((seat, serial)),
        _ => None,
    }
}

impl PopupHandler for State {
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        popup: &PopupSurface,
        configure: PopupConfigure,
    ) {
        let given = |length: i32| u32::try_from(length).unwrap_or(0).max(1);
        self.configured(
            |surface| surface.is_popup(popup),
            |surface| {
                if let Some(window) = surface.window.upgrade()
                    && let Some(popup) = window.popup()
                {
                    popup.place(configure.position);
                }
                Some((given(configure.width), given(configure.height)))
            },
        );
    }

    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, popup: &PopupSurface) {
        self.before_slint();
        let Some(index) = self
            .surfaces
            .iter()
            .position(|surface| surface.is_popup(popup))
        else {
            return;
        };
        tracing::debug!("popup dismissed by the compositor");
        self.dismiss(index);
    }
}

impl State {
    pub(crate) fn has_popups(&self) -> bool {
        self.xdg_shell.is_some()
    }

    /// Removes the popup surfaces that `which` names, topmost first, and closes them on Slint's
    /// side as a dismissal does.
    pub(super) fn close_popups(&mut self, which: &PopupsToClose) {
        while let Some(index) = self
            .surfaces
            .iter()
            .rposition(|surface| match &surface.role {
                Role::Popup(role) => match which {
                    PopupsToClose::All => true,
                    PopupsToClose::Grabbing => role.grabbing,
                    PopupsToClose::GrabbingOutside(layer) => {
                        role.grabbing && self.popup_root(role) != *layer
                    }
                },
                Role::Layer(_) | Role::Toplevel(_) | Role::Lock(_) => false,
            })
        {
            self.dismiss(index);
        }
    }

    /// Sends the grab and the initial commit of the popups created a turn ago, after the requests
    /// that came of their opening (the opener's keyboard change among them) went out.
    pub(super) fn start_popups(&mut self) {
        let mut moved = Vec::new();
        for (index, surface) in self.surfaces.iter_mut().enumerate() {
            if let Role::Popup(role) = &mut surface.role
                && let Some(Due(grab)) = role.start.advance()
            {
                if let Some((seat, serial)) = grab {
                    role.popup.xdg_popup().grab(&seat, serial);
                }
                role.popup.wl_surface().commit();
                if role.placement != role.sent && role.popup.xdg_popup().version() >= 3 {
                    moved.push(index);
                }
            }
        }
        // a popup that moved while it waited (a tooltip that follows the pointer) is placed once,
        // now that it has its initial commit
        for index in moved {
            let Some(Surface {
                role: Role::Popup(role),
                ..
            }) = self.surfaces.get_mut(index)
            else {
                continue;
            };
            let placement = role.placement;
            role.sent = placement;
            if let Some(positioner) = self.positioner(&placement)
                && let Some(Surface {
                    role: Role::Popup(role),
                    ..
                }) = self.surfaces.get(index)
            {
                role.popup.reposition(&positioner, 0);
            }
        }
    }

    /// The layer surface or toplevel a popup opens from, through the popups it is nested in.
    fn popup_root(&self, role: &PopupRole) -> WlSurface {
        let mut root = role.parent.clone();
        // nesting is shallow; the bound keeps a parent cycle from looping
        for _ in 0..self.surfaces.len() {
            let parent = self
                .surfaces
                .iter()
                .find_map(|surface| match &surface.role {
                    Role::Popup(popup) if surface.is(&root) => Some(popup.parent.clone()),
                    _ => None,
                });
            match parent {
                Some(parent) => root = parent,
                None => break,
            }
        }
        root
    }

    /// Closes the grabbing popups of other windows, for the layer surface of `weak` that takes
    /// the keyboard.
    pub(super) fn close_foreign_popups(&mut self, weak: &Weak<LayerWindow>) {
        let which = match self.surfaces.iter().find(|surface| surface.shows(weak)) {
            Some(surface) => PopupsToClose::GrabbingOutside(surface.wl_surface().clone()),
            None => PopupsToClose::Grabbing,
        };
        self.close_popups(&which);
    }

    /// Shows a popup as an `xdg_popup` of the surface of the element that opened it.
    pub(super) fn show_popup(
        &mut self,
        weak: &Weak<LayerWindow>,
        window: &LayerWindow,
        popup: &window::Popup,
    ) {
        let Some(owner) = popup.owner() else { return };
        // Slint closed it again before the loop came round
        let Some(record) = Opened::of(&owner, window) else {
            return;
        };
        if self.locking() {
            tracing::debug!(
                "closing a popup: the session is locked and its window isn't a lock window"
            );
            popup::close(&owner, window);
            return;
        }
        popup::pass_input_through(&owner, window);
        let parent = record.opener.and_then(|(adapter, opener)| {
            let parent = self
                .surfaces
                .iter()
                .find(|surface| surface.shows_adapter(&adapter))?;
            Some((parent, opener))
        });
        let Some((parent, opener)) = parent else {
            tracing::debug!("closing a popup whose window isn't shown");
            popup::close(&owner, window);
            return;
        };
        // lock windows get no child adapters, so this is unreachable; a lock surface can't have a
        // popup
        if parent.is_lock() {
            popup::close(&owner, window);
            return;
        }
        let placement = Placement::new(
            opener,
            popup.position(),
            window.preferred_size(),
            parent.size,
        );
        let (Some(xdg_shell), Some(positioner)) = (&self.xdg_shell, self.positioner(&placement))
        else {
            return;
        };
        let parent_surface = parent.wl_surface().clone();
        popup.set_parent(Weak::clone(&parent.window));
        let scale = parent.scale;
        let (parent_xdg, parent_layer, may_grab) = match &parent.role {
            Role::Layer(role) => (None, Some(role.layer.clone()), true),
            Role::Toplevel(role) => (Some(role.window.xdg_surface().clone()), None, true),
            Role::Popup(role) => (Some(role.popup.xdg_surface().clone()), None, role.grabbing),
            Role::Lock(_) => return,
        };

        let surface = self.compositor.create_surface(&self.qh);
        let (fractional, viewport) = self.scaling(&surface);
        // it fails only without xdg_wm_base, which `XdgShell` is
        let Ok(xdg_popup) = PopupSurface::from_surface(
            parent_xdg.as_ref(),
            &positioner,
            &self.qh,
            surface,
            xdg_shell,
        ) else {
            return;
        };
        if let Some(layer) = parent_layer {
            layer.get_popup(xdg_popup.xdg_popup());
        }
        let tooltip = popup.is_tooltip();
        let grab = popup_grab(
            self.seat.as_ref(),
            self.press.as_ref().map(|press| press.serial),
            may_grab,
            record.dismissable,
            tooltip,
        );
        if tooltip {
            self.set_input_region(xdg_popup.wl_surface(), Some(&[]));
        }
        tracing::debug!(?placement, grab = grab.is_some(), "popup created");
        let grabbing = grab.is_some();
        self.surfaces.push(Surface {
            window: Weak::clone(weak),
            role: Role::Popup(PopupRole {
                popup: xdg_popup,
                parent: parent_surface,
                placement,
                sent: placement,
                grabbing: grab.is_some(),
                start: PopupStart::Created(grab.map(|(seat, serial)| (seat.clone(), serial))),
                tooltip,
            }),
            fractional,
            viewport,
            size: placement.size(),
            scale,
            configured: false,
            mapped: false,
            frame_pending: false,
            entered: Vec::new(),
            followed: None,
            blur: None,
        });
        if grabbing {
            // committed in this turn, before the grab `start_popups` sends a turn later
            self.place_popup_keyboards();
        }
    }

    /// Makes a layer surface exclusive while a popup that grabs is open over it, and gives it
    /// back the interactivity its config and the touch keyboard ask for when the last one closed.
    pub(super) fn place_popup_keyboards(&mut self) {
        let locking = self.locking();
        let open: Vec<WlSurface> = self
            .surfaces
            .iter()
            .filter_map(|surface| match &surface.role {
                Role::Popup(role) if role.grabbing => Some(self.popup_root(role)),
                _ => None,
            })
            .collect();
        for surface in &mut self.surfaces {
            let Role::Layer(role) = &mut surface.role else {
                continue;
            };
            let has_popup = open.contains(role.layer.wl_surface());
            if has_popup == role.popup_keyboard {
                continue;
            }
            let before = role.keyboard(locking);
            role.popup_keyboard = has_popup;
            let after = role.keyboard(locking);
            if before != after {
                role.layer.set_keyboard_interactivity(sctk_keyboard(after));
                role.layer.commit();
                tracing::debug!(has_popup, "keyboard placed for a popup");
            }
        }
    }

    /// Moves or resizes a shown popup to where Slint asks for it now.
    pub(super) fn place_popup(&mut self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let Some(popup) = window.popup() else { return };
        let Some(index) = self.surfaces.iter().position(|surface| surface.shows(weak)) else {
            return;
        };
        let Some(owner) = popup.owner() else { return };
        let Some(Opened {
            opener: Some((_, opener)),
            ..
        }) = Opened::of(&owner, &window)
        else {
            return;
        };
        let Some(surface) = self.surfaces.get(index) else {
            return;
        };
        let parent_size = self
            .surfaces
            .iter()
            .find(|parent| Some(parent.wl_surface()) == surface.parent())
            .map_or((1, 1), |parent| parent.size);
        let placement = Placement::new(
            opener,
            popup.position(),
            window.preferred_size(),
            parent_size,
        );
        let Some(Surface {
            role: Role::Popup(role),
            ..
        }) = self.surfaces.get_mut(index)
        else {
            return;
        };
        if role.placement == placement {
            return;
        }
        if !matches!(role.start, PopupStart::Started) {
            role.placement = placement;
            return;
        }
        if role.popup.xdg_popup().version() < 3 {
            // without xdg_popup.reposition, a new popup takes the place of the old
            self.remove(index);
            self.show(weak);
            return;
        }
        role.placement = placement;
        role.sent = placement;
        if let Some(positioner) = self.positioner(&placement)
            && let Some(Surface {
                role: Role::Popup(role),
                ..
            }) = self.surfaces.get(index)
        {
            // the configure that answers brings the size
            role.popup.reposition(&positioner, 0);
        }
    }

    /// A positioner for `placement`; `None` without `xdg_wm_base`.
    fn positioner(&self, placement: &Placement) -> Option<XdgPositioner> {
        // it fails only without xdg_wm_base, which `XdgShell` is
        let positioner = XdgPositioner::new(self.xdg_shell.as_ref()?).ok()?;
        placement.apply(&positioner);
        Some(positioner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_waits_a_turn_and_starts_once() {
        let mut start = PopupStart::Created(None);
        assert!(start.advance().is_none());
        assert!(matches!(start.advance(), Some(Due(None))));
        assert!(start.advance().is_none());
    }

    #[test]
    fn a_popup_opened_by_a_touch_grabs_with_its_serial() {
        // the serial a touch down recorded is the last press when the popup opens
        let touch_down_serial = 42;
        assert_eq!(
            popup_grab(Some("seat"), Some(touch_down_serial), true, true, false),
            Some(("seat", 42))
        );
        assert_eq!(popup_grab(Some("seat"), None, true, true, false), None);
        assert_eq!(popup_grab(None::<&str>, Some(1), true, true, false), None);
        assert_eq!(popup_grab(Some("seat"), Some(1), false, true, false), None);
        assert_eq!(popup_grab(Some("seat"), Some(1), true, false, false), None);
        assert_eq!(popup_grab(Some("seat"), Some(1), true, true, true), None);
    }
}
