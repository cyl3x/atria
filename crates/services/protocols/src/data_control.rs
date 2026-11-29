//! `ext-data-control-v1` and `wlr-data-control-unstable-v1` behind one set of types: the two
//! protocols have the same requests and events, and the ext one is preferred where both exist.
//! The pipes the selection travels through are read and written here, on tasks, so that an owner
//! that never answers can hold up nothing but its own task.
//!
//! # Notes
//!
//! - **Clipboard.** The ext and wlr protocols have the same requests and events, so
//!   `data_control.rs` puts both behind one set of types (ext first) and a macro generates both
//!   dispatches. The device is made for the first seat while `Clipboard.selection` is read or a
//!   `ClipboardHistory` is placed; the compositor sends the current selection at once. A `selection` event names an offer
//!   whose formats came before it, and the service decides from them (`Handling::of`): a password
//!   manager's `x-kde-passwordManagerHint` means the selection is `secret` and is neither read nor
//!   kept; else a text format is read (UTF-8 formats first, then `text/plain`, `STRING`), else an
//!   image's size is counted (`image/png` first), else nothing is read. Reading asks the owner to
//!   write into a pipe, which wakes it at every copy, so it happens only while the selection is read or the history kept. The pipe is
//!   read on a task of the connection's `JoinSet` (aborted at the next selection and with the
//!   connection), with 3 s of patience and a limit (4 MiB of text kept, 64 MiB of an image counted
//!   and thrown away); text decodes lossily from UTF-8. Results come back over a channel the
//!   actor follows as the `reads` stream, tagged with the selection's generation so a late read of an
//!   earlier selection is dropped. **History** is in memory only, newest first, while
//!   a `ClipboardHistory` is placed: text within the quota of unpinned bytes it names (default
//!   1 MiB),
//!   entries without text (images as formats and size, files as formats) bounded by count (100), and unpinned text by count (500) as well as quota; an offer keeps 64 MIME types of at most 256 bytes (the password hint is kept wherever it comes), and at most 8 pipe reads and writes run at once, a further `send` descriptor being closed at once;
//!   text that is in the history moves to the front and keeps its pin; pinned entries survive
//!   eviction and `clear-history`; removing the last `ClipboardHistory` drops the history. A `Debug` of any text the
//!   crate carries prints its length only (`Text`). Setting: `set-text` and `copy(entry-id)` create a
//!   source offering four text formats and make it the selection; the source's `send` events write
//!   the text to the reader's pipe on a task. The text is served by the service, so setting works
//!   with nothing reading the clipboard, and the source then outlives the demand: when the last demand
//!   ends, `release_clipboard` drops the offers, the selection and the history but keeps the
//!   manager, the device and the one source, and
//!   the source's `cancelled` (another client took the selection) ends it and lets them go. In that state (`LiveClipboard::wanted` false) offers are destroyed on arrival,
//!   selections and reads are ignored and nothing is published; reading the clipboard again
//!   replaces the device to get the current selection. Memory is one selection (a PNG for a
//!   screenshot), replaced by the next set. The primary selection isn't read: its offers are
//!   released (not trivial: a second read per copy, and a second history). No thumbnails: decoding
//!   an image costs a decoder in the binary, for a preview a config can't ask for without the
//!   bytes.

use std::io;
use std::os::fd::OwnedFd;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::unix::pipe;
use tokio::task::JoinSet;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Proxy as _, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::ExtDataControlSourceV1,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
};

use crate::client::Client;
use crate::clipboard::{MAX_IMAGE, MAX_TEXT};

/// How long an owner has to answer a read, and a reader to take a write.
const PIPE_PATIENCE: Duration = Duration::from_secs(3);

/// The reads and writes of pipes that run at once. Each holds a descriptor for up to
/// [`PIPE_PATIENCE`], and a client that asks for the selection in a loop would otherwise use up
/// the process's limit, which the Wayland connection's own descriptors come out of.
const MAX_PIPE_TASKS: usize = 8;

#[derive(Debug)]
pub(crate) enum Manager {
    Ext(ExtDataControlManagerV1),
    Wlr(ZwlrDataControlManagerV1),
}

#[derive(Debug)]
pub(crate) enum Device {
    Ext(ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlDeviceV1),
}

#[derive(Debug, Clone)]
pub(crate) enum Offer {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

#[derive(Debug)]
pub(crate) enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

impl Manager {
    pub(crate) fn device(&self, seat: &WlSeat, qh: &QueueHandle<Client>) -> Device {
        match self {
            Self::Ext(manager) => Device::Ext(manager.get_data_device(seat, qh, ())),
            Self::Wlr(manager) => Device::Wlr(manager.get_data_device(seat, qh, ())),
        }
    }

    /// A source that offers `bytes` in each of `formats`; the bytes are the source's user data,
    /// which its `send` events write out.
    pub(crate) fn source(
        &self,
        bytes: std::sync::Arc<[u8]>,
        formats: &[&str],
        qh: &QueueHandle<Client>,
    ) -> Source {
        let source = match self {
            Self::Ext(manager) => Source::Ext(manager.create_data_source(qh, bytes)),
            Self::Wlr(manager) => Source::Wlr(manager.create_data_source(qh, bytes)),
        };
        for format in formats {
            source.offer(format);
        }
        source
    }

    pub(crate) fn destroy(&self) {
        match self {
            Self::Ext(manager) => manager.destroy(),
            Self::Wlr(manager) => manager.destroy(),
        }
    }
}

impl Device {
    pub(crate) fn set_selection(&self, source: Option<&Source>) {
        match (self, source) {
            (Self::Ext(device), None) => device.set_selection(None),
            (Self::Wlr(device), None) => device.set_selection(None),
            (Self::Ext(device), Some(Source::Ext(source))) => device.set_selection(Some(source)),
            (Self::Wlr(device), Some(Source::Wlr(source))) => device.set_selection(Some(source)),
            // a source is made by the manager its device came from
            _ => {}
        }
    }

    pub(crate) fn destroy(&self) {
        match self {
            Self::Ext(device) => device.destroy(),
            Self::Wlr(device) => device.destroy(),
        }
    }
}

impl Offer {
    pub(crate) fn id(&self) -> wayland_client::backend::ObjectId {
        match self {
            Self::Ext(offer) => offer.id(),
            Self::Wlr(offer) => offer.id(),
        }
    }

    pub(crate) fn receive(&self, mime: &str, fd: std::os::fd::BorrowedFd<'_>) {
        match self {
            Self::Ext(offer) => offer.receive(mime.to_owned(), fd),
            Self::Wlr(offer) => offer.receive(mime.to_owned(), fd),
        }
    }

    pub(crate) fn destroy(&self) {
        match self {
            Self::Ext(offer) => offer.destroy(),
            Self::Wlr(offer) => offer.destroy(),
        }
    }
}

impl Source {
    fn offer(&self, mime: &str) {
        match self {
            Self::Ext(source) => source.offer(mime.to_owned()),
            Self::Wlr(source) => source.offer(mime.to_owned()),
        }
    }

    pub(crate) fn destroy(&self) {
        match self {
            Self::Ext(source) => source.destroy(),
            Self::Wlr(source) => source.destroy(),
        }
    }
}

/// What to do with the bytes an owner writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    /// Keep them, up to [`MAX_TEXT`].
    Text,
    /// Count them, up to [`MAX_IMAGE`], and keep nothing.
    Count,
}

/// How a read ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    Text(Vec<u8>),
    Counted(u64),
    /// More than the limit.
    TooLarge,
    /// The owner didn't answer in time, or the pipe broke.
    Failed,
}

/// A pipe: the reading end for a task, the writing end for the owner.
pub(crate) fn pipe_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let (reader, writer) = io::pipe()?;
    Ok((reader.into(), writer.into()))
}

/// Reads what the owner writes into the other end of `reader`, until it closes it.
pub(crate) async fn read_pipe(reader: OwnedFd, reading: Reading) -> Read {
    let Ok(mut receiver) = pipe::Receiver::from_owned_fd(reader) else {
        return Read::Failed;
    };
    let answer = async {
        let mut kept = Vec::new();
        let mut counted: u64 = 0;
        let mut chunk = vec![0_u8; 64 << 10];
        loop {
            let read = receiver.read(&mut chunk).await?;
            if read == 0 {
                return Ok::<_, io::Error>(match reading {
                    Reading::Text => Read::Text(kept),
                    Reading::Count => Read::Counted(counted),
                });
            }
            counted = counted.saturating_add(read as u64);
            match reading {
                Reading::Text => {
                    if kept.len().saturating_add(read) > MAX_TEXT {
                        return Ok(Read::TooLarge);
                    }
                    kept.extend_from_slice(chunk.get(..read).unwrap_or_default());
                }
                Reading::Count => {
                    if counted > MAX_IMAGE {
                        return Ok(Read::TooLarge);
                    }
                }
            }
        }
    };
    match tokio::time::timeout(PIPE_PATIENCE, answer).await {
        Ok(Ok(read)) => read,
        Ok(Err(_)) | Err(_) => Read::Failed,
    }
}

/// Writes `bytes` to the reader that asked for them through `fd`, on `tasks`, unless
/// [`MAX_PIPE_TASKS`] are running: then `fd` is closed at once, which the reader sees as an empty
/// selection.
pub(crate) fn spawn_write(tasks: &mut JoinSet<()>, fd: OwnedFd, bytes: std::sync::Arc<[u8]>) {
    // a finished task keeps its slot until joined
    while tasks.try_join_next().is_some() {}
    if tasks.len() < MAX_PIPE_TASKS {
        tasks.spawn(write_pipe(fd, bytes));
    }
}

/// Writes `bytes` to the reader that asked for them through `fd`. A descriptor that isn't a pipe is
/// not written to: the compositors this runs on hand out pipes.
pub(crate) async fn write_pipe(fd: OwnedFd, bytes: std::sync::Arc<[u8]>) {
    let Ok(mut sender) = pipe::Sender::from_owned_fd(fd) else {
        return;
    };
    // a reader that goes away or takes too long just gets less: nothing to report
    let _outcome = tokio::time::timeout(PIPE_PATIENCE, async {
        sender.write_all(&bytes).await?;
        sender.shutdown().await
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::Arc;

    use super::*;

    /// Reads what `bytes` bytes written into a pipe come to, as an owner that closes it after.
    async fn read_written(reading: Reading, bytes: u64) -> Read {
        let (reader, writer) = pipe_pair().unwrap();
        let writing = std::thread::spawn(move || {
            let mut writer = std::fs::File::from(writer);
            let chunk = vec![b'a'; 64 << 10];
            let mut left = bytes;
            while left > 0 {
                let take = usize::try_from(left.min(chunk.len() as u64)).unwrap_or_default();
                // the reader goes away once it has refused
                if writer
                    .write_all(chunk.get(..take).unwrap_or_default())
                    .is_err()
                {
                    return;
                }
                left -= take as u64;
            }
        });
        let read = read_pipe(reader, reading).await;
        writing.join().unwrap();
        read
    }

    #[tokio::test(start_paused = true)]
    async fn an_owner_that_holds_the_pipe_open_without_writing_fails_at_the_patience() {
        let (reader, _held) = pipe_pair().unwrap();
        let started = tokio::time::Instant::now();
        assert!(matches!(
            read_pipe(reader, Reading::Text).await,
            Read::Failed
        ));
        assert_eq!(started.elapsed(), PIPE_PATIENCE);
    }

    #[tokio::test]
    async fn text_is_kept_up_to_the_cap_and_one_byte_more_is_too_large() {
        let kept = read_written(Reading::Text, MAX_TEXT as u64).await;
        assert!(matches!(kept, Read::Text(text) if text.len() == MAX_TEXT));
        let over = read_written(Reading::Text, MAX_TEXT as u64 + 1).await;
        assert!(matches!(over, Read::TooLarge));
    }

    #[tokio::test]
    async fn an_image_is_counted_up_to_the_cap_and_one_byte_more_is_too_large() {
        let counted = read_written(Reading::Count, MAX_IMAGE).await;
        assert!(matches!(counted, Read::Counted(MAX_IMAGE)));
        let over = read_written(Reading::Count, MAX_IMAGE + 1).await;
        assert!(matches!(over, Read::TooLarge));
    }

    #[tokio::test]
    async fn a_client_that_asks_for_the_selection_in_a_loop_holds_at_most_the_cap_of_pipes() {
        // larger than a pipe's buffer, so a write waits for a reader that never reads
        let bytes: Arc<[u8]> = vec![7; 1 << 20].into();
        let mut tasks = JoinSet::new();
        let mut readers = Vec::new();
        for _ in 0..100 {
            let (reader, writer) = pipe_pair().unwrap();
            spawn_write(&mut tasks, writer, Arc::clone(&bytes));
            readers.push(reader);
        }
        assert_eq!(tasks.len(), MAX_PIPE_TASKS);

        // the refused writes were closed unwritten, which their readers see as the end
        let mut closed = 0;
        for reader in readers {
            let mut receiver = pipe::Receiver::from_owned_fd(reader).unwrap();
            let mut buffer = [0_u8; 1];
            let read =
                tokio::time::timeout(Duration::from_millis(50), receiver.read(&mut buffer)).await;
            if matches!(read, Ok(Ok(0))) {
                closed += 1;
            }
        }
        assert_eq!(closed, 100 - MAX_PIPE_TASKS);
        tasks.abort_all();
    }
}
