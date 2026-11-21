use super::{Client, ReadDone};
use std::collections::HashMap;

use tokio::task::JoinSet;
use tracing::{debug, warn};
use wayland_client::backend::ObjectId;

use std::os::fd::AsFd as _;
use std::sync::Arc;

use crate::Command;
use crate::clipboard::{Handling, History, OfferedTypes};
use crate::data_control::{self, Device, Manager, Offer, Read, Reading, Source};
use crate::state::{ClipboardEntry, ClipboardKind, ClipboardState, EntryId, Selection, Text};

pub(super) struct OfferEntry {
    offer: Offer,
    mimes: OfferedTypes,
}

#[derive(Default)]
pub(super) struct LiveClipboard {
    pub(super) manager: Option<Manager>,
    pub(super) device: Option<Device>,
    pub(super) offers: HashMap<ObjectId, OfferEntry>,
    selection: Option<Selection>,
    /// The source of the selection this service set, while the compositor keeps it. It outlives
    /// the demand: until another client takes the selection over, it is served.
    pub(super) own: Option<Source>,
    /// Whether anything wants the clipboard read. Without, only `own` is kept, and nothing is
    /// read, recorded or published.
    wanted: bool,
    /// Counts selections, so that a read of an earlier one is told apart when it ends.
    generation: u64,
    pub(super) reads: JoinSet<()>,
    /// The writes of the selection this service set, which a new selection doesn't cut short.
    pub(super) writes: JoinSet<()>,
    history: History,
    wants_history: bool,
}

impl Client {
    /// Follows what is wanted: the selection when `wanted`, and the history, within the quota,
    /// when `history` has one.
    pub(super) fn watch_clipboard(&mut self, wanted: bool, history: Option<u64>) {
        match (wanted, self.clipboard.as_ref().map(|live| live.wanted)) {
            (true, None) => self.start_clipboard(history),
            (true, Some(true)) => self.keep_history(history),
            (true, Some(false)) => self.resume_clipboard(history),
            (false, Some(true)) => self.release_clipboard(),
            (false, Some(false) | None) => {}
        }
    }

    /// The data control manager and the seat's device, bound now.
    fn bind_data_control(&mut self) -> (Option<Manager>, Option<Device>) {
        self.bind_seat();
        let manager = self
            .globals
            .bind(&self.qh, 1..=1, ())
            .ok()
            .map(Manager::Ext)
            .or_else(|| {
                self.globals
                    .bind(&self.qh, 1..=2, ())
                    .ok()
                    .map(Manager::Wlr)
            });
        let device = manager
            .as_ref()
            .zip(self.seat.as_ref())
            .map(|(manager, seat)| manager.device(seat, &self.qh));
        (manager, device)
    }

    fn start_clipboard(&mut self, history: Option<u64>) {
        let (manager, device) = self.bind_data_control();
        debug!(
            manager = manager.is_some(),
            device = device.is_some(),
            "watching the clipboard"
        );
        self.clipboard = Some(LiveClipboard {
            manager,
            device,
            wanted: true,
            wants_history: history.is_some(),
            ..LiveClipboard::default()
        });
        if let Some(live) = &mut self.clipboard {
            live.history
                .set_quota(history.unwrap_or(crate::clipboard::DEFAULT_QUOTA));
        }
        self.refresh_clipboard();
    }

    /// Nothing wants the clipboard read any more: everything goes, except a selection this
    /// service set, which is served until another client replaces it.
    fn release_clipboard(&mut self) {
        let Some(live) = &mut self.clipboard else {
            return;
        };
        if live.own.is_none() {
            self.stop_clipboard();
            return;
        }
        live.wanted = false;
        live.wants_history = false;
        live.selection = None;
        live.history.drop_all();
        for (_, entry) in live.offers.drain() {
            entry.offer.destroy();
        }
        self.updates.clipboard = Some(ClipboardState::default());
    }

    /// The clipboard is wanted again while a selection of ours is served: a new device brings the
    /// current selection, which was ignored meanwhile.
    fn resume_clipboard(&mut self, history: Option<u64>) {
        let Some(live) = &mut self.clipboard else {
            return;
        };
        live.wanted = true;
        live.wants_history = history.is_some();
        live.history
            .set_quota(history.unwrap_or(crate::clipboard::DEFAULT_QUOTA));
        if let Some(device) = live.device.take() {
            device.destroy();
        }
        live.device = live
            .manager
            .as_ref()
            .zip(self.seat.as_ref())
            .map(|(manager, seat)| manager.device(seat, &self.qh));
        self.refresh_clipboard();
    }

    /// A selection this service set was replaced and nothing else wants the clipboard: its
    /// objects go.
    pub(super) fn release_idle_clipboard(&mut self) {
        if self
            .clipboard
            .as_ref()
            .is_some_and(|live| !live.wanted && live.own.is_none())
        {
            self.stop_clipboard();
        }
    }

    fn stop_clipboard(&mut self) {
        let Some(live) = self.clipboard.take() else {
            return;
        };
        for entry in live.offers.into_values() {
            entry.offer.destroy();
        }
        if let Some(source) = live.own {
            source.destroy();
        }
        if let Some(device) = live.device {
            device.destroy();
        }
        if let Some(manager) = live.manager {
            manager.destroy();
        }
        self.updates.clipboard = Some(ClipboardState::default());
    }

    /// The history is kept while wanted and gone when not; it starts with the selection.
    fn keep_history(&mut self, history: Option<u64>) {
        let Some(live) = &mut self.clipboard else {
            return;
        };
        let wanted = history.is_some();
        let quota = history.unwrap_or(crate::clipboard::DEFAULT_QUOTA);
        if live.history.quota() != quota {
            live.history.set_quota(quota);
            self.refresh_clipboard();
        }
        let Some(live) = &mut self.clipboard else {
            return;
        };
        if live.wants_history == wanted {
            return;
        }
        live.wants_history = wanted;
        if wanted {
            live.record_selection();
        } else {
            live.history.drop_all();
        }
        self.refresh_clipboard();
    }

    pub(super) fn refresh_clipboard(&mut self) {
        if let Some(live) = self.clipboard.as_ref().filter(|live| live.wanted) {
            self.updates.clipboard = Some(ClipboardState {
                supported: Some(live.device.is_some()),
                selection: live.selection.clone(),
                history: if live.wants_history {
                    live.history.entries().to_vec()
                } else {
                    Vec::new()
                },
            });
        }
    }

    pub(super) fn clipboard_offer(&mut self, offer: Offer) {
        match &mut self.clipboard {
            Some(live) if live.wanted => {
                live.offers.insert(
                    offer.id(),
                    OfferEntry {
                        offer,
                        mimes: OfferedTypes::default(),
                    },
                );
            }
            Some(_) | None => offer.destroy(),
        }
    }

    pub(super) fn clipboard_mime(&mut self, offer: &ObjectId, mime: String) {
        if let Some(entry) = self
            .clipboard
            .as_mut()
            .and_then(|live| live.offers.get_mut(offer))
        {
            entry.mimes.push(mime);
        }
    }

    /// The selection is now `offer`, or nothing. Its formats are known; text and the size of an
    /// image are read from the owner, which wakes it, so nothing else is.
    pub(super) fn clipboard_selection(&mut self, offer: Option<ObjectId>) {
        let Some(live) = self.clipboard.as_mut().filter(|live| live.wanted) else {
            return;
        };
        live.generation += 1;
        live.reads.abort_all();
        let chosen = offer.and_then(|id| live.offers.remove(&id));
        for (_, entry) in live.offers.drain() {
            entry.offer.destroy();
        }
        let Some(OfferEntry { offer, mimes }) = chosen else {
            live.selection = None;
            self.refresh_clipboard();
            return;
        };
        let mimes = mimes.into_vec();
        let plan = Handling::of(&mimes);
        live.selection = Some(Selection {
            kind: plan.kind(),
            mime_types: mimes.into(),
            text: None,
            size: None,
        });
        let reading = match &plan {
            Handling::Text(mime) => Some((mime, Reading::Text)),
            Handling::Image(mime) => Some((mime, Reading::Count)),
            Handling::Secret | Handling::Other => None,
        };
        if let Some((mime, reading)) = reading {
            match data_control::pipe_pair() {
                Ok((reader, writer)) => {
                    offer.receive(mime, writer.as_fd());
                    // the compositor's copy of the descriptor is the one that closes the pipe
                    drop(writer);
                    let generation = live.generation;
                    let finished = self.finished_reads.clone();
                    // a finished task keeps its slot until joined
                    while live.reads.try_join_next().is_some() {}
                    live.reads.spawn(async move {
                        let read = data_control::read_pipe(reader, reading).await;
                        // the receiver is gone when the connection is closing: nobody to tell
                        let _gone = finished.send(ReadDone {
                            generation,
                            reading,
                            read,
                        });
                    });
                }
                Err(error) => warn!(
                    error = &error as &dyn std::error::Error,
                    "no pipe to read the selection through"
                ),
            }
        } else {
            live.record_selection();
        }
        offer.destroy();
        self.refresh_clipboard();
    }

    pub(super) fn read_done(&mut self, done: ReadDone) {
        let Some(live) = self.clipboard.as_mut().filter(|live| live.wanted) else {
            return;
        };
        if done.generation != live.generation {
            return;
        }
        let Some(selection) = &mut live.selection else {
            return;
        };
        match (done.reading, done.read) {
            (Reading::Text, Read::Text(bytes)) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                selection.size = Some(bytes.len() as u64);
                selection.text = Some(Text(text.into()));
            }
            (Reading::Count, Read::Counted(size)) => selection.size = Some(size),
            _ => {}
        }
        live.record_selection();
        self.refresh_clipboard();
    }

    /// Makes `bytes` the selection, offered as each of `formats`.
    pub(super) fn set_clipboard_bytes(
        &mut self,
        bytes: Arc<[u8]>,
        formats: &[&str],
    ) -> Result<(), &'static str> {
        if self.clipboard.is_none() {
            self.bind_seat();
            // a write needs no window to want the clipboard: it binds what it needs, reads
            // nothing, and what it sets is served as after a read
            let (manager, device) = self.bind_data_control();
            if manager.is_none() || device.is_none() {
                return Err("the compositor has no data control protocol");
            }
            self.clipboard = Some(LiveClipboard {
                manager,
                device,
                ..LiveClipboard::default()
            });
        }
        let live = self
            .clipboard
            .as_mut()
            .ok_or("the clipboard is not wanted")?;
        let (Some(manager), Some(device)) = (&live.manager, &live.device) else {
            return Err("the compositor has no data control protocol");
        };
        let source = manager.source(bytes, formats, &self.qh);
        device.set_selection(Some(&source));
        if let Some(old) = live.own.replace(source) {
            old.destroy();
        }
        Ok(())
    }

    /// Makes `text` the selection, binding the clipboard for it if no window wants it.
    fn set_clipboard_text(&mut self, text: &str) {
        if let Err(reason) = self.set_clipboard_bytes(
            Arc::from(text.as_bytes()),
            &crate::clipboard::OFFERED_TEXT_FORMATS,
        ) {
            warn!(reason, "the clipboard is not set");
        }
    }

    pub(super) fn clipboard_command(&mut self, command: &Command) {
        match command {
            Command::SetClipboardText(text) => self.set_clipboard_text(&text.0),
            Command::CopyEntry(id) => {
                let text = self
                    .clipboard
                    .as_ref()
                    .and_then(|live| live.history.text_of(*id))
                    .cloned();
                if let Some(text) = text {
                    self.set_clipboard_text(&text.0);
                }
            }
            Command::PinEntry { id, pinned } => {
                if let Some(live) = &mut self.clipboard {
                    live.history.pin(*id, *pinned);
                }
            }
            Command::RemoveEntry(id) => {
                if let Some(live) = &mut self.clipboard {
                    live.history.remove(*id);
                }
            }
            Command::ClearHistory => {
                if let Some(live) = &mut self.clipboard {
                    live.history.clear();
                }
            }
            _ => return,
        }
        self.refresh_clipboard();
    }
}

impl LiveClipboard {
    /// Puts the selection in the history if it is wanted, complete and not secret.
    fn record_selection(&mut self) {
        if !self.wants_history {
            return;
        }
        let Some(selection) = &self.selection else {
            return;
        };
        let complete = match selection.kind {
            ClipboardKind::Text => selection.text.is_some(),
            ClipboardKind::Image => selection.size.is_some(),
            ClipboardKind::Other => true,
            ClipboardKind::Secret => false,
        };
        if !complete {
            return;
        }
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        self.history.add(ClipboardEntry {
            id: EntryId(0),
            pinned: false,
            time,
            kind: selection.kind,
            mime_types: selection.mime_types.clone(),
            text: selection.text.clone().unwrap_or_default(),
            size: selection.size.unwrap_or(0),
        });
    }
}
