//! A drag that starts in one of the windows. A `DragArea` asks for it inside the pointer's event
//! (`LayerWindow::start_drag`), and the event loop carries it out here before the next event, so
//! the serial of the press can't have gone stale: the source is made, the icon drawn, and the
//! compositor asked to start. From then on the compositor's events decide, through
//! [`Outgoing`], and the `DragArea` is told once how it ended (or that the drag goes on in the
//! window after all).
//!
//! The source offers what the drag's text and paths are, and each target that asks gets them
//! through the same incremental writers as a copy (`transfer.rs`). Whatever ends the drag drops the
//! source and the icon, frees the window to hide, and wakes the framework that waited for it.

use std::{
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use i_slint_core::{items::DragAction, window::WindowInner};
use smithay_client_toolkit::data_device_manager::data_source::DragSource;
use wayland_client::protocol::{
    wl_data_device_manager::DndAction, wl_data_source::WlDataSource, wl_surface::WlSurface,
};

use super::{
    State,
    drag_source::Offer,
    outgoing::{Ending, Outgoing},
};
use crate::{
    drag::Via,
    drag_icon::DragIcon,
    window::{LayerWindow, StartDrag},
};
use slint::platform::WindowAdapter;

/// A drag out of one of the windows, from the request until it ends.
pub(super) struct DragOut {
    machine: Outgoing,
    source: DragSource,
    offer: Offer,
    /// The window whose `DragArea` started it, which hears how it ended.
    window: Weak<LayerWindow>,
    /// The surface the drag started in.
    origin: WlSurface,
    via: Via,
    // the compositor draws it until the drag ends
    _icon: Option<DragIcon>,
}

impl State {
    /// Carries out a drag a `DragArea` asked for: the compositor is asked to start it, or the
    /// `DragArea` hears at once that it can't be.
    pub(super) fn start_drag_out(&mut self, drag: StartDrag) {
        let StartDrag {
            window,
            offer,
            actions,
            image,
            image_offset,
            origin,
        } = drag;
        // the press may have been released since the request, which the compositor would reject
        let current = self
            .shared
            .drag_origins
            .borrow()
            .for_window(|owner| owner.ptr_eq(&window))
            .is_some_and(|current| current.serial == origin.serial);
        let started = (current && self.drag_out.is_none() && !self.locking()).then(|| {
            let icon = DragIcon::new(&self.compositor, &self.shm, &self.qh, &image, image_offset);
            let source = self
                .shared
                .clipboard
                .borrow()
                .as_ref()
                .and_then(|clipboard| {
                    clipboard.start_drag(
                        &offer.types(),
                        actions,
                        &origin.surface,
                        icon.as_ref().map(DragIcon::surface),
                        origin.serial,
                    )
                });
            (source, icon)
        });
        let Some((Some(source), icon)) = started else {
            tracing::debug!(current, "drag not started");
            let button_down = self.shared.drag_origins.borrow().pointer_down();
            let ending = Outgoing::new(Instant::now()).cancelled(button_down);
            self.finish_drag(&window, ending);
            return;
        };
        tracing::debug!(types = ?offer.types(), via = ?origin.via, "drag source created");
        tracing::info!(target: "atria_test", event = "drag_out_created", via = ?origin.via);
        self.drag_out = Some(DragOut {
            machine: Outgoing::new(Instant::now()),
            source,
            offer,
            window,
            origin: origin.surface,
            via: origin.via,
            _icon: icon,
        });
    }

    /// Whether `source` is the drag out's.
    pub(super) fn is_drag_out(&self, source: &WlDataSource) -> bool {
        self.drag_out
            .as_ref()
            .is_some_and(|drag| drag.source.inner() == source)
    }

    /// What `mime` is asked of the drag out, for a target to read.
    pub(super) fn drag_out_payload(&self, mime: &str) -> Option<Rc<str>> {
        self.drag_out
            .as_ref()
            .and_then(|drag| drag.offer.payload(mime))
    }

    /// The compositor took the start: the pointer left the surface the drag started in, or a drag
    /// entered a surface of the shell.
    pub(super) fn drag_out_confirmed(&mut self, left: Option<&WlSurface>) {
        if let Some(drag) = &mut self.drag_out
            && left.is_none_or(|surface| *surface == drag.origin)
            && drag.machine.confirmed()
        {
            tracing::debug!("drag taken by the compositor");
            tracing::info!(target: "atria_test", event = "drag_out_taken");
        }
    }

    /// A target took the drop of drag `source`; whether it is the drag out.
    pub(super) fn drag_out_dropped(&mut self, source: &WlDataSource) -> bool {
        let Some(drag) = self.ours(source) else {
            return false;
        };
        drag.machine.dropped(Instant::now());
        tracing::debug!("drag dropped on a target");
        tracing::info!(target: "atria_test", event = "drag_out_dropped");
        true
    }

    /// The target of drag `source` is done; whether it is the drag out.
    pub(super) fn drag_out_finished(&mut self, source: &WlDataSource) -> bool {
        let Some(drag) = self.ours(source) else {
            return false;
        };
        let ending = drag.machine.finished();
        self.end_drag_out(ending);
        true
    }

    /// The compositor cancelled drag `source`, as it does when a start is rejected, nothing takes
    /// the drop, or the target leaves; whether it is the drag out. A source that was finished is
    /// gone by the cancel that follows its finish.
    pub(super) fn drag_out_cancelled(&mut self, source: &WlDataSource) -> bool {
        let down = self.shared.drag_origins.borrow().pointer_down();
        let Some(drag) = self.ours(source) else {
            return false;
        };
        let ending = drag.machine.cancelled(down);
        self.end_drag_out(ending);
        true
    }

    /// The compositor chose `action` for drag `source`; whether it is the drag out.
    pub(super) fn drag_out_action(&mut self, source: &WlDataSource, action: DndAction) -> bool {
        let Some(drag) = self.ours(source) else {
            return false;
        };
        drag.machine.chose(action);
        // the compositor's word that a target took the drag, which a test can wait for
        tracing::debug!(?action, "drag action chosen");
        tracing::info!(target: "atria_test", event = "drag_out_action_chosen", action = ?action);
        true
    }

    fn ours(&mut self, source: &WlDataSource) -> Option<&mut DragOut> {
        self.drag_out
            .as_mut()
            .filter(|drag| drag.source.inner() == source)
    }

    /// Ends the drag out as a cancel: the pointer or touch it came from went, the session locks, or
    /// the window or the config went.
    pub(super) fn abort_drag_out(&mut self) {
        self.end_drag_out(Ending::Report(DragAction::None));
    }

    /// The seat lost its pointer (`pointer`) or its touch: a drag that started from it ends.
    pub(super) fn drag_out_lost(&mut self, pointer: bool) {
        if self
            .drag_out
            .as_ref()
            .is_some_and(|drag| (drag.via == Via::Pointer) == pointer)
        {
            self.abort_drag_out();
        }
    }

    /// How long until the drag out has to end by itself, if there is one.
    pub(crate) fn drag_out_wait_in(&self) -> Option<Duration> {
        self.drag_out.as_ref().map(|drag| {
            drag.machine
                .deadline()
                .saturating_duration_since(Instant::now())
        })
    }

    /// Ends the drag out that ran out of time.
    pub(crate) fn expire_drag_out(&mut self) {
        if self
            .drag_out
            .as_ref()
            .is_some_and(|drag| drag.machine.expired(Instant::now()))
        {
            tracing::debug!("drag out timed out");
            tracing::info!(target: "atria_test", event = "drag_out_timed_out");
            self.abort_drag_out();
        }
    }

    /// Ends the drag out of a window that is gone: nothing is left to tell.
    pub(super) fn drag_out_window_gone(&mut self) {
        if self
            .drag_out
            .as_ref()
            .is_some_and(|drag| drag.window.strong_count() == 0)
        {
            self.abort_drag_out();
        }
    }

    fn end_drag_out(&mut self, ending: Ending) {
        let Some(drag) = self.drag_out.take() else {
            return;
        };
        let window = Weak::clone(&drag.window);
        tracing::debug!(?ending, "drag ended");
        tracing::info!(target: "atria_test", event = "drag_out_ended", how = ?ending);
        // the source and the icon go before the window hears of it
        drop(drag);
        if self.conn.flush().is_err() {
            tracing::debug!("the end of a drag didn't reach the compositor yet");
        }
        self.finish_drag(&window, ending);
    }

    /// Frees the window from its drag and tells its `DragArea` how it ended.
    fn finish_drag(&mut self, window: &Weak<LayerWindow>, ending: Ending) {
        *self.shared.dragging.borrow_mut() = None;
        self.shared.drag_ended.set(true);
        let Some(window) = window.upgrade() else {
            return;
        };
        self.before_slint();
        let inner = WindowInner::from_pub(window.window());
        match ending {
            Ending::Report(action) => inner.report_drag_finished(action),
            Ending::InWindow => inner.start_in_window_drag(),
        }
    }
}
