//! The data device's events: a drag coming into one of the windows, and the offers and sources of
//! the clipboard.
//!
//! A drag into a window follows the compositor's calls. `enter` finds the window and the types the
//! offer has that the window takes; with one, it starts the reads and holds the drag back from
//! Slint until the content is in, since Slint decides about a drag from its content. `motion` then
//! reaches the window's `DropArea`s as moves, and what they answer is told to the compositor when
//! it changes. `leave` ends it, `drop` hands the content over: `finish` goes out only for an action
//! the window returned and the compositor chose, since any other `finish` is a protocol error that
//! ends the connection. A window that goes, a lock that starts and a new `enter` end the drag in
//! the same way.

use std::rc::{Rc, Weak};

use super::{
    State,
    drop_payload::{
        Payload, TEXT_LIMIT, URI_LIST, URI_LIST_LIMIT, Wants, classify, decode_text, parse_uri_list,
    },
    incoming::{Incoming, Step, Tell, Told, allowed, may_finish, wire},
};
use crate::{
    clipboard::Clipboard,
    scale::narrow,
    transfer::{Finished, ReadKind},
    window::LayerWindow,
};
use i_slint_core::{
    DataTransfer,
    api::LogicalPosition,
    input::{BackendDragEvent, KeyboardModifiers},
    items::{AllowedDragActions, DragAction, DropEvent, compute_proposed_action},
    platform::WindowAdapter,
    window::WindowInner,
};
use smithay_client_toolkit::data_device_manager::{
    WritePipe,
    data_device::DataDeviceHandler,
    data_offer::{DataOfferHandler, DragOffer},
    data_source::DataSourceHandler,
};
use std::time::Duration;
use wayland_client::{
    Connection, QueueHandle,
    protocol::{
        wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
        wl_data_source::WlDataSource, wl_surface::WlSurface,
    },
};

/// How long a source has to write what a drop reads, in total. Hovering must feel live, so a source
/// slower than this is rejected for this enter and not asked again on the next motion.
const READ_TIMEOUT: Duration = Duration::from_secs(1);

/// A drag into one of the windows.
pub(super) struct Drag {
    machine: Incoming,
    /// The surface it came in at, which says which window it is for even after the window is gone.
    surface: WlSurface,
    window: Weak<LayerWindow>,
    wants: Wants,
    /// The reads that haven't ended.
    pending: u8,
    payload: Payload,
    data: Option<DataTransfer>,
    allowed: AllowedDragActions,
}

impl DataDeviceHandler for State {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        x: f64,
        y: f64,
        surface: &WlSurface,
    ) {
        self.drag_entered(surface, (x, y));
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.drag_end(false);
        self.incoming = None;
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        let step = self
            .incoming
            .as_mut()
            .map(|drag| drag.machine.motion((x, y)));
        if let Some(step) = step {
            self.drag_step(step);
        }
    }

    // a paste reads the selection offer when it happens
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some(step) = self
            .incoming
            .as_ref()
            .map(|drag| drag.machine.drop_performed())
        else {
            // not a drag this client took: leave the offer, and the source is cancelled
            if let Some(offer) = self.drag_offer() {
                offer.destroy();
            }
            return;
        };
        self.drag_step(step);
        self.incoming = None;
    }
}

// the drag's offer carries its actions: `drag_offer` reads them when needed
impl DataOfferHandler for State {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl State {
    fn drag_offer(&self) -> Option<DragOffer> {
        self.shared
            .clipboard
            .borrow()
            .as_ref()
            .and_then(Clipboard::drag_offer)
    }

    fn drag_entered(&mut self, surface: &WlSurface, position: (f64, f64)) {
        // a drag that was never told to leave (the compositor's offer for it is gone already)
        self.drag_end(false);
        self.incoming = None;
        // a drag that enters a surface of the shell was taken by the compositor, whoever began it
        self.drag_out_confirmed(None);
        let Some(offer) = self.drag_offer() else {
            return;
        };
        let window = self.window_of(surface);
        let wants = offer.with_mime_types(classify);
        // the clipboard refuses while locked, and so does a drop
        let readable = window.is_some() && !wants.is_none() && !self.locking();
        self.drag_generation = self.drag_generation.wrapping_add(1);
        let generation = self.drag_generation;
        let pending = if readable {
            self.start_reads(&offer, wants, generation)
        } else {
            0
        };
        tracing::debug!(
            generation,
            text = ?wants.text,
            files = wants.files,
            reads = pending,
            "drag entered"
        );
        tracing::info!(
            target: "atria_test",
            event = "drag_in_entered",
            generation,
            text = wants.text.is_some(),
            files = wants.files,
            reads = u64::from(pending),
        );
        let (machine, step) = Incoming::enter(generation, position, pending > 0);
        self.incoming = Some(Drag {
            machine,
            surface: surface.clone(),
            window: window.as_ref().map_or_else(Weak::new, Rc::downgrade),
            wants,
            pending,
            payload: Payload::default(),
            data: None,
            allowed: allowed(offer.source_actions),
        });
        self.drag_step(step);
    }

    /// Starts the reads of the types the window takes; how many started.
    fn start_reads(&mut self, offer: &DragOffer, wants: Wants, generation: u64) -> u8 {
        let mut started = 0;
        let reads = [
            (wants.text, ReadKind::Text, TEXT_LIMIT),
            (
                wants.files.then_some(URI_LIST),
                ReadKind::Files,
                URI_LIST_LIMIT,
            ),
        ];
        for (mime, kind, limit) in reads {
            let Some(mime) = mime else { continue };
            let pipe = match offer.receive(mime.to_owned()) {
                Ok(pipe) => pipe,
                Err(error) => {
                    tracing::debug!(%error, mime, "drop read not started");
                    continue;
                }
            };
            if self
                .transfers
                .read(pipe.into(), generation, kind, READ_TIMEOUT, limit)
            {
                tracing::debug!(generation, ?kind, mime, "drop read started");
                tracing::info!(target: "atria_test", event = "drag_in_read_started", generation, kind = ?kind);
                started += 1;
            }
        }
        started
    }

    /// A read of a drop ended, or gave up.
    pub(crate) fn read_finished(&mut self, finished: Finished) {
        let Finished {
            generation,
            kind,
            result,
        } = finished;
        let bytes = match result {
            Ok(bytes) => {
                tracing::debug!(generation, ?kind, length = bytes.len(), "drop read done");
                tracing::info!(target: "atria_test", event = "drag_in_read_done", generation, kind = ?kind, length = u64::try_from(bytes.len()).unwrap_or_default());
                bytes
            }
            Err(reason) => {
                tracing::debug!(
                    generation,
                    ?kind,
                    reason = reason.reason(),
                    "drop read gave up"
                );
                tracing::info!(target: "atria_test", event = "drag_in_read_gave_up", generation, kind = ?kind, reason = reason.reason());
                Vec::new()
            }
        };
        let Some(drag) = self
            .incoming
            .as_mut()
            .filter(|drag| drag.machine.reading(generation))
        else {
            return;
        };
        match kind {
            ReadKind::Text => drag.payload.text = decode_text(bytes),
            ReadKind::Files => drag.payload.files = parse_uri_list(&bytes),
        }
        drag.pending = drag.pending.saturating_sub(1);
        if drag.pending > 0 {
            return;
        }
        let readable = !drag.payload.is_empty();
        tracing::debug!(
            generation,
            text = drag.payload.text.is_some(),
            files = drag.payload.files.as_ref().map_or(0, Vec::len),
            "drop payload read"
        );
        tracing::info!(
            target: "atria_test",
            event = "drag_in_payload",
            generation,
            text = drag.payload.text.is_some(),
            files = u64::try_from(drag.payload.files.as_ref().map_or(0, Vec::len)).unwrap_or_default(),
        );
        if readable {
            drag.data = Some(drag.payload.transfer());
        }
        let step = drag.machine.read_done(generation, readable);
        self.drag_step(step);
    }

    /// Ends the reads that were not ended by their own, as `expire_transfers`.
    pub(crate) fn expire_transfers(&mut self) {
        for finished in self.transfers.expire(std::time::Instant::now()) {
            self.read_finished(finished);
        }
    }

    fn drag_step(&mut self, step: Step) {
        match step {
            Step::Nothing => {}
            Step::Reject => self.drag_tell(Tell::Refuse),
            Step::Abandon => {
                tracing::debug!("drag dropped on a window that took nothing");
                if let Some(offer) = self.drag_offer() {
                    offer.destroy();
                }
            }
            Step::Move(position) => self.drag_moved(position),
            Step::Leave => {
                self.drag_dispatch(BackendDragEvent::Leave);
            }
            Step::Drop(position) => self.drag_dropped(position),
        }
    }

    /// Tells the compositor what the window takes of the drag.
    fn drag_tell(&self, tell: Tell) {
        let Some(offer) = self.drag_offer() else {
            return;
        };
        match tell {
            Tell::Same => {}
            Tell::Refuse => {
                offer.accept_mime_type(offer.serial, None);
                offer.set_actions(DndAction::empty(), DndAction::empty());
            }
            Tell::Accept((mime, action)) => {
                tracing::debug!(mime, ?action, "drag accepted");
                offer.accept_mime_type(offer.serial, Some(mime.to_owned()));
                offer.set_actions(wire(action), wire(action));
            }
        }
    }

    fn drag_dispatch(&mut self, event: BackendDragEvent) -> Option<DragAction> {
        let window = self.incoming.as_ref()?.window.upgrade()?;
        self.before_slint();
        WindowInner::from_pub(window.window()).process_drag_event(event)
    }

    /// The drag is over the window at `position`: Slint decides what the window takes.
    fn drag_moved(&mut self, position: (f64, f64)) {
        let Some(drag) = &self.incoming else { return };
        let (Some(data), true) = (drag.data.clone(), drag.window.strong_count() > 0) else {
            self.drag_end(true);
            return;
        };
        let allowed = drag.allowed;
        let accepted = drag.payload.accepted(drag.wants);
        // the compositor sends no key events during a drag: no modifier proposes
        let mut event = DropEvent::default();
        event.data = data;
        event.position = LogicalPosition::new(narrow(position.0), narrow(position.1));
        event.proposed_action = compute_proposed_action(KeyboardModifiers::default(), allowed);
        let answer = self
            .drag_dispatch(BackendDragEvent::Move { event, allowed })
            .filter(|action| matches!(action, DragAction::Copy | DragAction::Move));
        let told: Option<Told> = answer.zip(accepted).map(|(action, mime)| (mime, action));
        let Some(tell) = self
            .incoming
            .as_mut()
            .map(|drag| drag.machine.answered(told))
        else {
            return;
        };
        self.drag_tell(tell);
    }

    /// The drag was dropped on a window that took it: the window reads it, and the source is
    /// finished with the action the compositor chose, if the window returned one.
    fn drag_dropped(&mut self, position: (f64, f64)) {
        let Some(drag) = &self.incoming else { return };
        let (Some(data), Some((_, action))) = (drag.data.clone(), drag.machine.told()) else {
            self.drag_step(Step::Abandon);
            return;
        };
        let allowed = drag.allowed;
        let mut event = DropEvent::default();
        event.data = data;
        event.position = LogicalPosition::new(narrow(position.0), narrow(position.1));
        event.proposed_action = action;
        let returned = self.drag_dispatch(BackendDragEvent::Drop { event, allowed });
        let Some(offer) = self.drag_offer() else {
            return;
        };
        if may_finish(returned, offer.selected_action) {
            tracing::debug!(?returned, "drag dropped");
            tracing::info!(target: "atria_test", event = "drag_in_dropped", action = ?returned);
            offer.finish();
        } else {
            tracing::debug!(
                ?returned,
                "drag dropped on a window that returned no action"
            );
        }
        offer.destroy();
    }

    /// Ends the drag in progress: its reads are cancelled, Slint is told it left if it was told of
    /// it, and with `refuse` the compositor is told nothing is taken. The compositor's `leave` and
    /// the next `enter` need no word of it.
    pub(super) fn drag_end(&mut self, refuse: bool) {
        let Some(drag) = self.incoming.as_mut() else {
            return;
        };
        let generation = drag.machine.generation();
        let step = drag.machine.end();
        drag.pending = 0;
        for _ in 0..self.transfers.cancel_reads(generation) {
            tracing::debug!(generation, "drop read cancelled");
            tracing::info!(target: "atria_test", event = "drag_in_read_cancelled", generation);
        }
        if step == Step::Leave {
            tracing::debug!(generation, "drag left");
            tracing::info!(target: "atria_test", event = "drag_in_left", generation);
            self.drag_dispatch(BackendDragEvent::Leave);
        }
        if refuse {
            self.drag_tell(Tell::Refuse);
        }
    }

    /// The window of `surface` goes: a drag into it is over.
    pub(super) fn drag_surface_gone(&mut self, surface: &WlSurface) {
        if self
            .incoming
            .as_ref()
            .is_some_and(|drag| drag.surface == *surface)
        {
            self.drag_end(true);
        }
    }
}

impl DataSourceHandler for State {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        fd: WritePipe,
    ) {
        let text = if self.is_drag_out(source) {
            self.drag_out_payload(&mime)
        } else {
            self.shared
                .clipboard
                .borrow()
                .as_ref()
                .and_then(|clipboard| clipboard.payload(source, &mime))
        };
        if let Some(text) = text {
            self.transfers.write(fd.into(), text);
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.drag_out_cancelled(source) {
            return;
        }
        if let Some(clipboard) = self.shared.clipboard.borrow_mut().as_mut() {
            clipboard.cancelled(source);
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.drag_out_dropped(source);
    }

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.drag_out_finished(source);
    }

    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        action: DndAction,
    ) {
        self.drag_out_action(source, action);
    }
}
