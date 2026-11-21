//! The clipboard of the protocols service against a fake compositor that speaks
//! `ext_data_control_v1` and `zwlr_data_control_v1` and does what sway's real clipboard tools never
//! do on cue: a selection replaced while it is being read, an owner that goes away mid-read, a
//! device that finishes, a primary selection, another client taking our selection over. The
//! assertions are on the `ClipboardState` the service publishes and on the requests, and the pipes,
//! the compositor sees; the real sway of the headless session covers wl-copy and wl-paste
//! (`tests/headless.rs`).

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

#[path = "fake/mod.rs"]
mod fake;

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atria_core::spawn_blocking;
use atria_protocols::{ClipboardKind, ClipboardState, Text};
use fake::{Base, Command, Started, child, until};
use tempfile::TempDir;
use tokio::task::LocalSet;
use wayland_protocols::ext::data_control::v1::server::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::{self, ExtDataControlManagerV1},
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols_wlr::data_control::v1::server::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::{self, ZwlrDataControlManagerV1},
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_seat::WlSeat;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

const UTF8: &str = "text/plain;charset=utf-8";
const SECRET: &str = "x-kde-passwordManagerHint";

/// What the compositor saw a client do.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    DeviceCreated,
    /// `set_selection`: the source's id and the formats it offered, or nothing.
    SetSelection(Option<(u32, Vec<String>)>),
    /// `receive` on an offer, in this format.
    Received {
        offer: u32,
        mime: String,
    },
    OfferDestroyed(u32),
    SourceDestroyed(u32),
}

/// A global the compositor advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Proto {
    Seat,
    Ext,
    Wlr,
}

/// A device of either family.
enum Dev {
    Ext(ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlDeviceV1),
}

enum Off {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

enum Src {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

/// What a client told a source it offers; the id tells sources apart in [`Seen`].
struct SourceData {
    id: u32,
    mimes: Mutex<Vec<String>>,
}

#[derive(Default)]
struct Compositor {
    seen: Vec<Seen>,
    devices: Vec<Dev>,
    offers: Vec<(u32, Off)>,
    sources: Vec<(u32, Src)>,
    /// The descriptors clients gave to `receive`, waiting to be written to or dropped.
    received: Vec<(u32, OwnedFd)>,
    counter: u32,
}

type State = Base<Compositor>;
type Fake = fake::Fake<Compositor>;

impl Dev {
    fn is_alive(&self) -> bool {
        match self {
            Self::Ext(device) => device.is_alive(),
            Self::Wlr(device) => device.is_alive(),
        }
    }

    /// An offer announced by this device, with its formats.
    fn offer(&self, handle: &DisplayHandle, id: u32, mimes: &[&str]) -> Off {
        match self {
            Self::Ext(device) => {
                let offer: ExtDataControlOfferV1 = child::<_, _, State>(handle, device, id);
                device.data_offer(&offer);
                for mime in mimes {
                    offer.offer((*mime).into());
                }
                Off::Ext(offer)
            }
            Self::Wlr(device) => {
                let offer: ZwlrDataControlOfferV1 = child::<_, _, State>(handle, device, id);
                device.data_offer(&offer);
                for mime in mimes {
                    offer.offer((*mime).into());
                }
                Off::Wlr(offer)
            }
        }
    }

    fn selection(&self, offer: Option<&Off>) {
        match (self, offer) {
            (Self::Ext(device), None) => device.selection(None),
            (Self::Wlr(device), None) => device.selection(None),
            (Self::Ext(device), Some(Off::Ext(offer))) => device.selection(Some(offer)),
            (Self::Wlr(device), Some(Off::Wlr(offer))) => device.selection(Some(offer)),
            _ => {}
        }
    }

    fn primary_selection(&self, offer: &Off) {
        match (self, offer) {
            (Self::Ext(device), Off::Ext(offer)) => device.primary_selection(Some(offer)),
            (Self::Wlr(device), Off::Wlr(offer)) => device.primary_selection(Some(offer)),
            _ => {}
        }
    }

    fn finished(&self) {
        match self {
            Self::Ext(device) => device.finished(),
            Self::Wlr(device) => device.finished(),
        }
    }
}

impl Src {
    fn send(&self, mime: &str, fd: BorrowedFd<'_>) {
        match self {
            Self::Ext(source) => source.send(mime.into(), fd),
            Self::Wlr(source) => source.send(mime.into(), fd),
        }
    }

    fn cancelled(&self) {
        match self {
            Self::Ext(source) => source.cancelled(),
            Self::Wlr(source) => source.cancelled(),
        }
    }
}

macro_rules! fake_family {
    ($variant:ident, $manager:ident, $device:ident, $offer:ident, $source:ident,
     $manager_mod:ident, $device_mod:ident, $offer_mod:ident, $source_mod:ident) => {
        impl GlobalDispatch<$manager, ()> for State {
            fn bind(
                _state: &mut Self,
                _handle: &DisplayHandle,
                _client: &Client,
                resource: New<$manager>,
                (): &(),
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(resource, ());
            }
        }

        impl Dispatch<$manager, ()> for State {
            fn request(
                state: &mut Self,
                _client: &Client,
                _manager: &$manager,
                request: $manager_mod::Request,
                (): &(),
                _handle: &DisplayHandle,
                init: &mut DataInit<'_, Self>,
            ) {
                match request {
                    $manager_mod::Request::GetDataDevice { id, .. } => {
                        state.inner.devices.push(Dev::$variant(init.init(id, ())));
                        state.inner.seen.push(Seen::DeviceCreated);
                    }
                    $manager_mod::Request::CreateDataSource { id } => {
                        state.inner.counter += 1;
                        let data = Arc::new(SourceData {
                            id: state.inner.counter,
                            mimes: Mutex::default(),
                        });
                        let source = init.init(id, Arc::clone(&data));
                        state.inner.sources.push((data.id, Src::$variant(source)));
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<$device, ()> for State {
            fn request(
                state: &mut Self,
                _client: &Client,
                _device: &$device,
                request: $device_mod::Request,
                (): &(),
                _handle: &DisplayHandle,
                _init: &mut DataInit<'_, Self>,
            ) {
                if let $device_mod::Request::SetSelection { source } = request {
                    let set = source.as_ref().and_then(|source| {
                        let data = source.data::<Arc<SourceData>>()?;
                        let mimes = data.mimes.lock().unwrap().clone();
                        Some((data.id, mimes))
                    });
                    state.inner.seen.push(Seen::SetSelection(set));
                }
            }
        }

        impl Dispatch<$offer, u32> for State {
            fn request(
                state: &mut Self,
                _client: &Client,
                _offer: &$offer,
                request: $offer_mod::Request,
                id: &u32,
                _handle: &DisplayHandle,
                _init: &mut DataInit<'_, Self>,
            ) {
                if let $offer_mod::Request::Receive { mime_type, fd } = request {
                    state.inner.received.push((*id, fd));
                    state.inner.seen.push(Seen::Received {
                        offer: *id,
                        mime: mime_type,
                    });
                }
            }

            fn destroyed(state: &mut Self, _client: ClientId, _offer: &$offer, id: &u32) {
                state.inner.seen.push(Seen::OfferDestroyed(*id));
            }
        }

        impl Dispatch<$source, Arc<SourceData>> for State {
            fn request(
                _state: &mut Self,
                _client: &Client,
                _source: &$source,
                request: $source_mod::Request,
                data: &Arc<SourceData>,
                _handle: &DisplayHandle,
                _init: &mut DataInit<'_, Self>,
            ) {
                if let $source_mod::Request::Offer { mime_type } = request {
                    data.mimes.lock().unwrap().push(mime_type);
                }
            }

            fn destroyed(
                state: &mut Self,
                _client: ClientId,
                _source: &$source,
                data: &Arc<SourceData>,
            ) {
                state.inner.seen.push(Seen::SourceDestroyed(data.id));
            }
        }
    };
}

fake_family!(
    Ext,
    ExtDataControlManagerV1,
    ExtDataControlDeviceV1,
    ExtDataControlOfferV1,
    ExtDataControlSourceV1,
    ext_data_control_manager_v1,
    ext_data_control_device_v1,
    ext_data_control_offer_v1,
    ext_data_control_source_v1
);

fake_family!(
    Wlr,
    ZwlrDataControlManagerV1,
    ZwlrDataControlDeviceV1,
    ZwlrDataControlOfferV1,
    ZwlrDataControlSourceV1,
    zwlr_data_control_manager_v1,
    zwlr_data_control_device_v1,
    zwlr_data_control_offer_v1,
    zwlr_data_control_source_v1
);

impl State {
    fn advertise(handle: &DisplayHandle, proto: Proto) {
        match proto {
            Proto::Seat => handle.create_global::<State, WlSeat, ()>(1, ()),
            Proto::Ext => handle.create_global::<State, ExtDataControlManagerV1, ()>(1, ()),
            Proto::Wlr => handle.create_global::<State, ZwlrDataControlManagerV1, ()>(2, ()),
        };
    }

    fn device(&self) -> &Dev {
        self.inner
            .devices
            .iter()
            .rev()
            .find(|device| device.is_alive())
            .expect("a bound device")
    }

    fn has_device(&self) -> bool {
        self.inner.devices.iter().any(Dev::is_alive)
    }

    /// A new offer from the device with these formats, not yet the selection.
    fn offer(&mut self, handle: &DisplayHandle, mimes: &[&str]) -> u32 {
        self.inner.counter += 1;
        let id = self.inner.counter;
        let offer = self.device().offer(handle, id, mimes);
        self.inner.offers.push((id, offer));
        id
    }

    fn offered(&self, id: u32) -> &Off {
        &self
            .inner
            .offers
            .iter()
            .find(|(held, _)| *held == id)
            .expect("an offer")
            .1
    }

    fn select(&mut self, id: u32) {
        self.device().selection(Some(self.offered(id)));
    }

    fn take_descriptor(&mut self, offer: u32) -> OwnedFd {
        let at = self
            .inner
            .received
            .iter()
            .position(|(held, _)| *held == offer)
            .expect("a receive on the offer");
        self.inner.received.remove(at).1
    }

    /// Makes the source send in `mime`: the reading end of the pipe it writes to.
    fn ask(&self, source: u32, mime: &str) -> OwnedFd {
        let (reader, writer) = std::io::pipe().expect("a pipe");
        let (_, held) = self
            .inner
            .sources
            .iter()
            .find(|(id, _)| *id == source)
            .expect("a source");
        held.send(mime, writer.as_fd());
        reader.into()
    }
}

fn rig_dir(protos: &[Proto]) -> (TempDir, Fake) {
    let dir = TempDir::new().unwrap();
    let fake = fake::Fake::start(
        dir.path(),
        "fake-data-control-0",
        Compositor::default(),
        |_state, handle| {
            for proto in protos {
                State::advertise(handle, *proto);
            }
        },
    );
    (dir, fake)
}

/// The compositor with `protos`, and the service connected to it, wanting nothing yet.
async fn rig(protos: &[Proto]) -> (TempDir, Fake, Started) {
    let (dir, fake) = rig_dir(protos);
    let running = fake::start(&fake.socket).await;
    (dir, fake, running)
}

/// A rig of one family, the clipboard wanted and its device made.
async fn wanted(family: Proto, history: bool) -> (TempDir, Fake, Started) {
    let (dir, fake, running) = rig(&[Proto::Seat, family]).await;
    running.commands.send(Command::WantClipboard(true));
    if history {
        running.commands.send(Command::WantClipboardHistory(true));
    }
    fake.until(|state| state.has_device(), |bound| *bound).await;
    (dir, fake, running)
}

const FAMILIES: [Proto; 2] = [Proto::Ext, Proto::Wlr];

impl Fake {
    async fn seen_until(&self, check: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        self.until(|state| state.inner.seen.clone(), |seen| check(seen))
            .await
    }

    fn seen(&self) -> Vec<Seen> {
        self.call(|state, _| state.inner.seen.clone())
    }

    /// A new selection offering `mimes`; the offer's id.
    fn copy_offer(&self, mimes: &'static [&'static str]) -> u32 {
        self.call(move |state, handle| {
            let id = state.offer(handle, mimes);
            state.select(id);
            id
        })
    }

    /// Waits for the service to ask for the offer, and takes the descriptor it gave.
    async fn asked(&self, offer: u32) -> File {
        self.seen_until(|seen| {
            seen.iter()
                .any(|seen| matches!(seen, Seen::Received { offer: held, .. } if *held == offer))
        })
        .await;
        File::from(self.call(move |state, _| state.take_descriptor(offer)))
    }

    /// A text selection the owner answers at once.
    async fn copy_text(&self, text: &str) -> u32 {
        let offer = self.copy_offer(&[UTF8]);
        let mut pipe = self.asked(offer).await;
        pipe.write_all(text.as_bytes()).unwrap();
        offer
    }
}

fn selected_text(state: &ClipboardState, wanted: &str) -> bool {
    state.selection.as_ref().is_some_and(|selection| {
        selection
            .text
            .as_ref()
            .is_some_and(|text| &*text.0 == wanted)
    })
}

fn history_texts(state: &ClipboardState) -> Vec<&str> {
    state.history.iter().map(|entry| &*entry.text.0).collect()
}

/// Long enough for what the compositor sent to have been handled, where nothing observable
/// follows from it.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(250)).await;
}

#[tokio::test]
async fn a_selection_is_read_in_the_best_text_format_it_offers() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, false).await;
                let state = until(&mut running.states.clipboard, |state| {
                    state.supported.is_some()
                })
                .await;
                assert_eq!(state.supported, Some(true), "{family:?}");

                let offer = fake.copy_offer(&["text/html", "text/plain", UTF8]);
                // known at once, from the formats; the text follows from the owner
                let state = until(&mut running.states.clipboard, |state| {
                    state.selection.is_some()
                })
                .await;
                let selection = state.selection.unwrap();
                assert_eq!(selection.kind, ClipboardKind::Text);
                assert_eq!(*selection.mime_types.0, ["text/html", "text/plain", UTF8]);
                assert_eq!(selection.text, None);

                let mut pipe = fake.asked(offer).await;
                assert!(
                    fake.seen().contains(&Seen::Received {
                        offer,
                        mime: UTF8.into()
                    }),
                    "{family:?}"
                );
                pipe.write_all("héllo".as_bytes()).unwrap();
                drop(pipe);
                let state = until(&mut running.states.clipboard, |state| {
                    selected_text(state, "héllo")
                })
                .await;
                assert_eq!(state.selection.unwrap().size, Some(6));
                // the offer is let go once it was asked
                fake.seen_until(|seen| seen.contains(&Seen::OfferDestroyed(offer)))
                    .await;
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn a_selection_replaced_mid_read_leaves_only_the_new_one() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, true).await;
                let first = fake.copy_offer(&[UTF8]);
                let mut slow = fake.asked(first).await;

                fake.copy_text("second").await;
                until(&mut running.states.clipboard, |state| {
                    selected_text(state, "second")
                })
                .await;

                // the owner of the first answers late: its reader is gone, and the answer with it
                slow.write_all(b"first").unwrap_or_default();
                drop(slow);
                settle().await;
                let state = running.states.clipboard.get();
                assert!(selected_text(&state, "second"), "{family:?}");
                assert_eq!(history_texts(&state), ["second"], "{family:?}");
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn an_owner_that_closes_the_pipe_without_writing_ends_the_read() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, true).await;
                let offer = fake.copy_offer(&[UTF8]);
                // the owner went away: its end of the pipe closes with nothing written
                drop(fake.asked(offer).await);

                let state = until(&mut running.states.clipboard, |state| {
                    state
                        .selection
                        .as_ref()
                        .is_some_and(|selection| selection.size.is_some())
                })
                .await;
                assert!(selected_text(&state, ""), "{family:?}");

                // and the next copy is read as ever
                fake.copy_text("after").await;
                let state = until(&mut running.states.clipboard, |state| {
                    selected_text(state, "after")
                })
                .await;
                assert_eq!(history_texts(&state)[0], "after");
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn a_selection_that_goes_away_mid_read_leaves_nothing_behind() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, true).await;
                let offer = fake.copy_offer(&[UTF8]);
                let mut pipe = fake.asked(offer).await;
                until(&mut running.states.clipboard, |state| {
                    state.selection.is_some()
                })
                .await;

                fake.call(|state, _| state.device().selection(None));
                until(&mut running.states.clipboard, |state| {
                    state.selection.is_none()
                })
                .await;

                pipe.write_all(b"too late").unwrap_or_default();
                drop(pipe);
                settle().await;
                let state = running.states.clipboard.get();
                assert_eq!(state.selection, None, "{family:?}");
                assert!(state.history.is_empty(), "{family:?}");
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn a_finished_device_makes_the_clipboard_unsupported() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, false).await;
                until(&mut running.states.clipboard, |state| {
                    state.supported == Some(true)
                })
                .await;
                fake.call(|state, _| state.device().finished());
                until(&mut running.states.clipboard, |state| {
                    state.supported == Some(false)
                })
                .await;
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn the_primary_selection_is_neither_read_nor_published_nor_kept() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, true).await;
                fake.copy_text("regular").await;
                until(&mut running.states.clipboard, |state| {
                    selected_text(state, "regular")
                })
                .await;

                let primary = fake.call(|state, handle| {
                    let id = state.offer(handle, &[UTF8]);
                    state.device().primary_selection(state.offered(id));
                    id
                });
                // the offer is let go unread
                fake.seen_until(|seen| seen.contains(&Seen::OfferDestroyed(primary)))
                    .await;
                settle().await;
                assert!(
                    !fake.seen().iter().any(
                        |seen| matches!(seen, Seen::Received { offer, .. } if *offer == primary)
                    ),
                    "{family:?}"
                );
                let state = running.states.clipboard.get();
                assert!(selected_text(&state, "regular"), "{family:?}");
                assert_eq!(history_texts(&state), ["regular"], "{family:?}");

                // and the regular selection that follows is read as ever
                fake.copy_text("next").await;
                until(&mut running.states.clipboard, |state| {
                    selected_text(state, "next")
                })
                .await;
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn history_records_each_copy_once_and_no_secret() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, mut running) = wanted(family, true).await;
                fake.copy_text("alpha").await;
                let state = until(&mut running.states.clipboard, |state| {
                    history_texts(state) == ["alpha"]
                })
                .await;
                assert_eq!(state.history[0].kind, ClipboardKind::Text);

                fake.copy_text("beta").await;
                until(&mut running.states.clipboard, |state| {
                    history_texts(state) == ["beta", "alpha"]
                })
                .await;

                // the same text again moves to the front instead of repeating
                fake.copy_text("alpha").await;
                until(&mut running.states.clipboard, |state| {
                    history_texts(state) == ["alpha", "beta"]
                })
                .await;

                // a selection without text is recorded by its formats, once
                fake.copy_offer(&["application/x-thing"]);
                let state = until(&mut running.states.clipboard, |state| {
                    state.history.len() == 3
                })
                .await;
                assert_eq!(state.history[0].kind, ClipboardKind::Other);

                // a pin is set, and set back
                let id = state.history[1].id;
                for pinned in [true, false] {
                    running.commands.send(Command::PinEntry { id, pinned });
                    until(&mut running.states.clipboard, |state| {
                        state
                            .history
                            .iter()
                            .any(|entry| entry.id == id && entry.pinned == pinned)
                    })
                    .await;
                }

                // a password manager's is neither read nor kept
                let secret = fake.copy_offer(&[UTF8, SECRET]);
                let state = until(&mut running.states.clipboard, |state| {
                    state
                        .selection
                        .as_ref()
                        .is_some_and(|selection| selection.kind == ClipboardKind::Secret)
                })
                .await;
                settle().await;
                assert_eq!(state.history.len(), 3, "{family:?}");
                assert_eq!(running.states.clipboard.get().history.len(), 3);
                assert!(
                    !fake.seen().iter().any(
                        |seen| matches!(seen, Seen::Received { offer, .. } if *offer == secret)
                    ),
                    "{family:?}"
                );
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn a_selection_we_set_serves_its_bytes_and_ends_when_another_client_copies() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, running) = wanted(family, false).await;
                running
                    .commands
                    .send(Command::SetClipboardText(Text("our text".into())));
                let seen = fake
                    .seen_until(|seen| {
                        seen.iter()
                            .any(|seen| matches!(seen, Seen::SetSelection(Some(_))))
                    })
                    .await;
                let Some(Seen::SetSelection(Some((source, mimes)))) = seen.last().cloned() else {
                    panic!("a selection was set, {seen:?}");
                };
                assert_eq!(
                    mimes,
                    [UTF8, "text/plain", "UTF8_STRING", "STRING"],
                    "{family:?}"
                );

                // every format a reader asks for gets the bytes
                for mime in &mimes {
                    let reader = fake.call({
                        let mime = mime.clone();
                        move |state, _| state.ask(source, &mime)
                    });
                    let bytes = spawn_blocking(move || {
                        let mut bytes = Vec::new();
                        File::from(reader).read_to_end(&mut bytes).unwrap();
                        bytes
                    })
                    .await
                    .unwrap();
                    assert_eq!(bytes, b"our text", "{family:?} {mime}");
                }

                // another client copies: the compositor ends our source, and we let it go once
                fake.call(move |state, _| {
                    let (_, held) = state
                        .inner
                        .sources
                        .iter()
                        .find(|(id, _)| *id == source)
                        .unwrap();
                    held.cancelled();
                });
                fake.seen_until(|seen| seen.contains(&Seen::SourceDestroyed(source)))
                    .await;

                // a new copy of ours makes a new source, and doesn't end the cancelled one again
                running
                    .commands
                    .send(Command::SetClipboardText(Text("again".into())));
                let seen = fake
                    .seen_until(|seen| {
                        seen.iter()
                            .filter(|seen| matches!(seen, Seen::SetSelection(Some(_))))
                            .count()
                            == 2
                    })
                    .await;
                settle().await;
                let seen_now = fake.seen();
                assert_eq!(seen_now.len(), seen.len(), "{family:?}: {seen_now:?}");
                assert_eq!(
                    seen_now
                        .iter()
                        .filter(|seen| **seen == Seen::SourceDestroyed(source))
                        .count(),
                    1
                );
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn a_selection_we_set_without_a_want_lets_the_connection_go_when_it_is_cancelled() {
    LocalSet::new()
        .run_until(async {
            for family in FAMILIES {
                let (_dir, fake, running) = rig(&[Proto::Seat, family]).await;
                running
                    .commands
                    .send(Command::SetClipboardText(Text("kept".into())));
                let seen = fake
                    .seen_until(|seen| {
                        seen.iter()
                            .any(|seen| matches!(seen, Seen::SetSelection(Some(_))))
                    })
                    .await;
                let Some(Seen::SetSelection(Some((source, _)))) = seen.last().cloned() else {
                    panic!("a selection was set, {seen:?}");
                };
                // nothing wants the clipboard, and the source keeps the connection open
                settle().await;
                assert!(fake.call(|state, _| state.has_device()), "{family:?}");

                fake.call(move |state, _| {
                    let (_, held) = state
                        .inner
                        .sources
                        .iter()
                        .find(|(id, _)| *id == source)
                        .unwrap();
                    held.cancelled();
                });
                fake.until(|state| state.has_device(), |bound| !*bound)
                    .await;
                running.shutdown().await;
            }
        })
        .await;
}

#[tokio::test]
async fn ext_data_control_is_preferred_where_both_exist() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&[Proto::Seat, Proto::Wlr, Proto::Ext]).await;
            running.commands.send(Command::WantClipboard(true));
            fake.until(|state| state.has_device(), |bound| *bound).await;
            assert!(fake.call(|state, _| matches!(state.device(), Dev::Ext(_))));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn without_data_control_the_clipboard_is_unsupported() {
    LocalSet::new()
        .run_until(async {
            let (_dir, _fake, mut running) = rig(&[Proto::Seat]).await;
            running.commands.send(Command::WantClipboard(true));
            let state = until(&mut running.states.clipboard, |state| {
                state.supported == Some(false)
            })
            .await;
            assert_eq!(state.selection, None);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_new_selection_does_not_cut_a_paste_of_ours_short() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = wanted(Proto::Ext, false).await;
            let text = "x".repeat(1 << 20);
            running
                .commands
                .send(Command::SetClipboardText(Text(text.clone().into())));
            let seen = fake
                .seen_until(|seen| {
                    seen.iter()
                        .any(|seen| matches!(seen, Seen::SetSelection(Some(_))))
                })
                .await;
            let Some(Seen::SetSelection(Some((source, _)))) = seen.last().cloned() else {
                panic!("a selection was set, {seen:?}");
            };
            // a reader that has not drained the pipe yet: the write is under way
            let reader = fake.call(move |state, _| state.ask(source, UTF8));
            settle().await;

            // another client copies while the paste goes on
            fake.call(|state, handle| {
                let offer = state.offer(handle, &[UTF8]);
                state.select(offer);
            });
            settle().await;

            let bytes = spawn_blocking(move || {
                let mut bytes = Vec::new();
                File::from(reader).read_to_end(&mut bytes).unwrap();
                bytes
            })
            .await
            .unwrap();
            assert_eq!(bytes.len(), text.len());
            running.shutdown().await;
        })
        .await;
}
