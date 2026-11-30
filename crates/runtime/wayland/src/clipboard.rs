//! The clipboard of the seat: paste into and copy out of the shell's text fields.
//!
//! Slint's `TextInput` asks the platform for text on Ctrl+V and hands it text on Ctrl+C and
//! Ctrl+X, and both calls are synchronous. This module owns the data device and the source of this
//! client's own copy; it doesn't decide which fields may copy (Slint refuses a password field) or
//! when the session is locked (`WaylandPlatform` refuses then). A paste reads the selection on
//! demand, bounded in time and size.

use std::{
    io::Read,
    os::fd::AsFd,
    rc::Rc,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, poll},
    time::Timespec,
};
use smithay_client_toolkit::data_device_manager::{
    DataDeviceManagerState,
    data_device::DataDevice,
    data_offer::DragOffer,
    data_source::{CopyPasteSource, DragSource},
};
use wayland_client::protocol::{
    wl_data_device_manager::DndAction, wl_seat::WlSeat, wl_surface::WlSurface,
};
use wayland_client::{Connection, Proxy, QueueHandle, protocol::wl_data_source::WlDataSource};

use crate::{
    state::State,
    transfer::{GaveUp, Progress, Reader, non_blocking},
};

/// How long a paste waits for the owner of the selection to write its text, in total.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_millis(200);

/// The most text a paste takes.
pub(crate) const READ_LIMIT: usize = 1 << 20;

/// The text types, in the order a paste prefers them and a copy offers them.
pub(crate) const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// The text type of an offer to read, if it has one.
pub(crate) fn pick_text_type(offered: &[String]) -> Option<&'static str> {
    TEXT_TYPES
        .into_iter()
        .find(|wanted| offered.iter().any(|offered| offered == wanted))
}

/// Reads `source` until it ends, for at most `timeout` in total and `limit` bytes. Blocks: a
/// paste is synchronous.
pub(crate) fn read_bounded(
    source: &mut (impl Read + AsFd),
    timeout: Duration,
    limit: usize,
) -> Result<Vec<u8>, GaveUp> {
    let mut reader = Reader::new(Instant::now(), timeout, limit);
    // a pipe that doesn't block, so that the reader takes what is there and no more
    non_blocking(&*source).map_err(|_error| GaveUp::Failed)?;
    loop {
        let remaining = reader
            .deadline()
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(GaveUp::TimedOut)?;
        let wait = Timespec {
            tv_sec: 0,
            tv_nsec: i64::from(remaining.subsec_nanos()),
        };
        let mut fds = [PollFd::new(&*source, PollFlags::IN)];
        match poll(&mut fds, Some(&wait)) {
            Ok(0) => return Err(GaveUp::TimedOut),
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(GaveUp::Failed),
        }
        match reader.feed(source, Instant::now()) {
            Progress::Pending => {}
            Progress::Done(bytes) => return Ok(bytes),
            Progress::GaveUp(reason) => return Err(reason),
        }
    }
}

/// The text of a paste: valid UTF-8 or nothing.
pub(crate) fn into_text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes).ok()
}

/// What this client copied and still offers.
struct Own {
    source: CopyPasteSource,
    text: Rc<str>,
}

/// The seat's data device, and the copy this client offers.
pub(crate) struct Clipboard {
    conn: Connection,
    qh: QueueHandle<State>,
    manager: DataDeviceManagerState,
    device: Option<DataDevice>,
    own: Option<Own>,
}

impl Clipboard {
    pub(crate) fn new(
        manager: DataDeviceManagerState,
        conn: Connection,
        qh: QueueHandle<State>,
    ) -> Self {
        Self {
            conn,
            qh,
            manager,
            device: None,
            own: None,
        }
    }

    /// Gets the data device of the first seat.
    pub(crate) fn seat(&mut self, seat: &WlSeat) {
        if self.device.is_none() {
            self.device = Some(self.manager.get_data_device(&self.qh, seat));
        }
    }

    /// The drag that is over one of the windows, if the compositor offered one.
    pub(crate) fn drag_offer(&self) -> Option<DragOffer> {
        self.device.as_ref()?.data().drag_offer()
    }

    /// Whether a drag can start: the seat has a data device and the manager has the version that
    /// has actions.
    pub(crate) fn can_drag(&self) -> bool {
        self.device.is_some() && self.manager.data_device_manager().version() >= 3
    }

    /// Starts a drag of `types` for `serial` from `origin`, with `icon` under the pointer, and
    /// returns its source. `None` without a data device.
    ///
    /// The source gets its actions where it is made: sctk's `DragSource::set_actions` sends the
    /// request twice, which a compositor answers by ending the connection.
    pub(crate) fn start_drag(
        &self,
        types: &[&str],
        actions: DndAction,
        origin: &WlSurface,
        icon: Option<&WlSurface>,
        serial: u32,
    ) -> Option<DragSource> {
        let device = self.device.as_ref()?;
        let source =
            self.manager
                .create_drag_and_drop_source(&self.qh, types.iter().copied(), actions);
        source.start_drag(device, origin, icon, serial);
        if self.conn.flush().is_err() {
            tracing::debug!("the drag didn't reach the compositor yet");
        }
        Some(source)
    }

    /// The text of the selection, read now: the owner of the selection writes it when asked, and
    /// nothing is read ahead. Blocks the UI thread for at most [`READ_TIMEOUT`]; Slint's paste is
    /// synchronous. This client's own copy answers without a round trip through the compositor,
    /// which the blocked loop could not serve. `None` when there is no text, or the read gave up.
    pub(crate) fn paste(&self) -> Option<String> {
        if let Some(own) = &self.own {
            return Some(own.text.to_string());
        }
        let offer = self.device.as_ref()?.data().selection_offer()?;
        let text_type = offer.with_mime_types(pick_text_type)?;
        let mut pipe = offer.receive(text_type.to_owned()).ok()?;
        if self.conn.flush().is_err() {
            tracing::debug!("gave up pasting: the request didn't reach the compositor");
            return None;
        }
        match read_bounded(&mut pipe, READ_TIMEOUT, READ_LIMIT) {
            Ok(bytes) => {
                tracing::trace!(length = bytes.len(), "pasted");
                into_text(bytes)
            }
            Err(reason) => {
                tracing::debug!(reason = reason.reason(), "gave up pasting");
                None
            }
        }
    }

    /// Offers `text` as the selection, with the serial of the seat's last input event.
    pub(crate) fn copy(&mut self, text: &str, serial: u32) {
        let Some(device) = &self.device else {
            return;
        };
        let source = self.manager.create_copy_paste_source(&self.qh, TEXT_TYPES);
        source.set_selection(device, serial);
        self.own = Some(Own {
            source,
            text: Rc::from(text),
        });
        if self.conn.flush().is_err() {
            tracing::debug!("the copy didn't reach the compositor yet");
        }
    }

    /// What this client's copy offers as `mime`, for the source `source`; `None` when `source`
    /// isn't this client's copy or the type isn't one it offers.
    pub(crate) fn payload(&self, source: &WlDataSource, mime: &str) -> Option<Rc<str>> {
        self.own
            .as_ref()
            .filter(|own| own.source.inner() == source)
            .filter(|_| TEXT_TYPES.contains(&mime))
            .map(|own| Rc::clone(&own.text))
    }

    /// Forgets this client's copy when `source` is the one another client's selection replaced.
    pub(crate) fn cancelled(&mut self, source: &WlDataSource) {
        if self
            .own
            .as_ref()
            .is_some_and(|own| own.source.inner() == source)
        {
            self.own = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Write, pipe};

    use super::*;

    fn types(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_text_type_is_the_first_of_the_preferred_order_the_offer_has() {
        assert_eq!(
            pick_text_type(&types(&[
                "text/plain",
                "UTF8_STRING",
                "text/plain;charset=utf-8"
            ])),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            pick_text_type(&types(&["text/plain", "UTF8_STRING"])),
            Some("UTF8_STRING")
        );
        assert_eq!(pick_text_type(&types(&["text/plain"])), Some("text/plain"));
    }

    #[test]
    fn an_offer_of_a_password_hint_and_text_still_has_its_text_type() {
        assert_eq!(
            pick_text_type(&types(&["x-kde-passwordManagerHint", "text/plain"])),
            Some("text/plain")
        );
    }

    #[test]
    fn an_offer_without_text_has_no_text_type() {
        assert_eq!(pick_text_type(&types(&["image/png", "text/html"])), None);
        assert_eq!(pick_text_type(&[]), None);
    }

    #[test]
    fn a_read_returns_what_the_writer_wrote_up_to_its_end() {
        let (mut reader, mut writer) = pipe().unwrap();
        writer.write_all(b"hello").unwrap();
        drop(writer);
        assert_eq!(
            read_bounded(&mut reader, Duration::from_secs(1), 16),
            Ok(b"hello".to_vec())
        );
    }

    #[test]
    fn a_read_over_the_limit_gives_up() {
        let (mut reader, mut writer) = pipe().unwrap();
        writer.write_all(&[b'a'; 100]).unwrap();
        drop(writer);
        assert_eq!(
            read_bounded(&mut reader, Duration::from_secs(1), 99),
            Err(GaveUp::TooLarge)
        );
    }

    #[test]
    fn a_read_of_a_writer_that_never_finishes_gives_up_at_the_timeout() {
        let (mut reader, writer) = pipe().unwrap();
        let start = Instant::now();
        assert_eq!(
            read_bounded(&mut reader, Duration::from_millis(50), 16),
            Err(GaveUp::TimedOut)
        );
        assert!(start.elapsed() < Duration::from_millis(500));
        drop(writer);
    }

    #[test]
    fn a_slow_writer_counts_against_the_total_time_not_per_read() {
        let (mut reader, mut writer) = pipe().unwrap();
        let drip = std::thread::spawn(move || {
            for _ in 0..20 {
                if writer.write_all(b"a").is_err() {
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(20));
            }
        });
        let start = Instant::now();
        assert_eq!(
            read_bounded(&mut reader, Duration::from_millis(100), 1024),
            Err(GaveUp::TimedOut)
        );
        assert!(start.elapsed() < Duration::from_millis(400));
        drop(reader);
        drip.join().unwrap();
    }

    #[test]
    fn text_that_is_not_utf8_is_nothing() {
        assert_eq!(into_text(b"caf\xc3\xa9".to_vec()), Some("café".to_owned()));
        assert_eq!(into_text(vec![0xff, 0xfe]), None);
    }
}
