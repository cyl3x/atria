//! Whether the Bluetooth radios are blocked, from the kernel's rfkill device, and lifting a soft
//! block.
//!
//! Reading `/dev/rfkill` yields one event per radio right after it's opened, then one per change,
//! so it's followed without polling: tokio's `AsyncFd` waits until it's readable. Writing a
//! `CHANGE_ALL` event for the Bluetooth type to it is what `rfkill unblock bluetooth` does. udev
//! makes the device readable for everyone (mode 0664) and systemd's `uaccess` tag adds a write
//! permission for the user of the seat's active session; anyone else can only read it.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::task::{Context, Poll, Waker, ready};

use atria_core::actor::PollNext;
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tracing::debug;

use crate::state::Rfkill;

/// `struct rfkill_event` without the `hard_block_reasons` byte that kernel 5.11 added: the kernel
/// sends readers this much unless they ask for more, one event per read.
const EVENT_SIZE: usize = 8;
const TYPE_BLUETOOTH: u8 = 2;
const OP_ADD: u8 = 0;
const OP_DEL: u8 = 1;
const OP_CHANGE: u8 = 2;
const OP_CHANGE_ALL: u8 = 3;

/// Where the service reads and lifts rfkill blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RfkillSource {
    /// The kernel's rfkill device, `/dev/rfkill`, or a file that behaves like it. Opened for
    /// writing too where that's allowed, read-only otherwise.
    Device(PathBuf),
    /// A Unix stream socket the service connects to, for tests. Whoever listens there plays the
    /// kernel: it sends an event of 8 bytes per radio, then one per change, and receives the
    /// events the service writes.
    Socket(PathBuf),
}

/// An rfkill event: `idx`, `type`, `op`, `soft`, `hard`, in the host's byte order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Event {
    pub(crate) index: u32,
    pub(crate) kind: u8,
    pub(crate) op: u8,
    pub(crate) soft: bool,
    pub(crate) hard: bool,
}

impl Event {
    pub(crate) fn parse(bytes: [u8; EVENT_SIZE]) -> Self {
        let [a, b, c, d, kind, op, soft, hard] = bytes;
        Self {
            index: u32::from_ne_bytes([a, b, c, d]),
            kind,
            op,
            soft: soft != 0,
            hard: hard != 0,
        }
    }

    pub(crate) fn encode(self) -> [u8; EVENT_SIZE] {
        let [a, b, c, d] = self.index.to_ne_bytes();
        [
            a,
            b,
            c,
            d,
            self.kind,
            self.op,
            u8::from(self.soft),
            u8::from(self.hard),
        ]
    }

    /// What `rfkill unblock bluetooth` writes: lift the soft block of every Bluetooth radio.
    fn unblock_bluetooth() -> Self {
        Self {
            index: 0,
            kind: TYPE_BLUETOOTH,
            op: OP_CHANGE_ALL,
            soft: false,
            hard: false,
        }
    }
}

/// The Bluetooth radios' blocks, by rfkill index.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Radios(BTreeMap<u32, (bool, bool)>);

impl Radios {
    pub(crate) fn apply(&mut self, event: Event) {
        if event.kind != TYPE_BLUETOOTH {
            return;
        }
        match event.op {
            OP_ADD | OP_CHANGE => {
                self.0.insert(event.index, (event.soft, event.hard));
            }
            OP_DEL => {
                self.0.remove(&event.index);
            }
            // CHANGE_ALL is a request; the kernel answers it with a CHANGE per radio
            _ => {}
        }
    }

    pub(crate) fn state(&self, can_unblock: bool) -> Rfkill {
        Rfkill {
            soft_blocked: self.0.values().any(|&(soft, _)| soft),
            hard_blocked: self.0.values().any(|&(_, hard)| hard),
            can_unblock,
        }
    }
}

/// The open rfkill device and the radios read from it.
#[derive(Debug)]
pub(crate) struct RfkillDevice {
    fd: AsyncFd<OwnedFd>,
    writable: bool,
    radios: Radios,
}

impl RfkillDevice {
    /// Opens the device and reads the event per radio the kernel queues when it's opened, so the
    /// first state already has them.
    pub(crate) fn open(source: &RfkillSource) -> io::Result<Self> {
        let (fd, writable) = match source {
            RfkillSource::Device(path) => {
                let flags = OFlags::NONBLOCK | OFlags::CLOEXEC;
                match rustix::fs::open(path, OFlags::RDWR | flags, Mode::empty()) {
                    Ok(fd) => (fd, true),
                    Err(Errno::ACCESS | Errno::PERM | Errno::ROFS) => {
                        debug!(path = %path.display(), "rfkill isn't writable, reading it only");
                        (
                            rustix::fs::open(path, OFlags::RDONLY | flags, Mode::empty())?,
                            false,
                        )
                    }
                    Err(errno) => return Err(errno.into()),
                }
            }
            RfkillSource::Socket(path) => {
                let socket = UnixStream::connect(path)?;
                socket.set_nonblocking(true)?;
                (OwnedFd::from(socket), true)
            }
        };
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: the AsyncFd owns the descriptor, which stays open and the same until \
                      it's dropped"
        )]
        let fd = AsyncFd::with_interest(fd, Interest::READABLE)?;
        let mut device = Self {
            fd,
            writable,
            radios: Radios::default(),
        };
        loop {
            match read_event(device.fd.get_ref()) {
                Ok(Some(event)) => device.radios.apply(event),
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(device),
                Err(error) => return Err(error),
            }
        }
    }

    /// Takes every event waiting; `Pending` keeps `cx`'s waker with the device until one comes.
    ///
    /// # Errors
    ///
    /// When reading fails, or the device ends, as a socket does when its peer closes it.
    pub(crate) fn poll_changed(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            let mut ready = ready!(self.fd.poll_read_ready(cx))?;
            let mut changed = false;
            // until the device is empty, when try_io clears the readiness
            while let Ok(event) = ready.try_io(|fd| read_event(fd.get_ref())) {
                if let Some(event) = event? {
                    debug!(?event, "rfkill event");
                    self.radios.apply(event);
                    changed = true;
                }
            }
            if changed {
                return Poll::Ready(Ok(()));
            }
        }
    }

    /// Takes the events waiting now, and whether there were any. The device isn't polled while
    /// nothing reads its state, so this brings it up to date first.
    ///
    /// # Errors
    ///
    /// As [`poll_changed`](Self::poll_changed).
    pub(crate) fn refresh(&mut self) -> io::Result<bool> {
        match self.poll_changed(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(changed) => changed.map(|()| true),
            Poll::Pending => Ok(false),
        }
    }

    pub(crate) fn state(&self) -> Rfkill {
        self.radios.state(self.writable)
    }

    /// A descriptor to write an unblock to, off the services thread: `None` when the device was
    /// opened read-only or can't be duplicated.
    pub(crate) fn writer(&self) -> Option<OwnedFd> {
        if !self.writable {
            return None;
        }
        self.fd
            .get_ref()
            .try_clone()
            .inspect_err(|error| debug!(%error, "can't duplicate the rfkill descriptor"))
            .ok()
    }
}

/// Reads one event; `None` for a read too short to be one. `WouldBlock` once the device is empty.
fn read_event(fd: &OwnedFd) -> io::Result<Option<Event>> {
    let mut bytes = [0; EVENT_SIZE];
    match rustix::io::read(fd, &mut bytes)? {
        0 => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the rfkill device ended",
        )),
        EVENT_SIZE => Ok(Some(Event::parse(bytes))),
        _ => Ok(None),
    }
}

/// Lifts the soft block of every Bluetooth radio, as `rfkill unblock bluetooth` does. A driver may
/// call into the firmware for it, so it runs on a blocking thread.
///
/// # Errors
///
/// When the write fails.
pub(crate) fn unblock(fd: &OwnedFd) -> io::Result<()> {
    let written = rustix::io::write(fd, &Event::unblock_bluetooth().encode())?;
    if written == EVENT_SIZE {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "the rfkill device took part of the event",
        ))
    }
}

impl PollNext for RfkillDevice {
    type Item = io::Result<()>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_changed(cx).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(index: u32, kind: u8, op: u8, soft: bool, hard: bool) -> Event {
        Event {
            index,
            kind,
            op,
            soft,
            hard,
        }
    }

    #[test]
    fn an_event_reads_back_what_was_written() {
        let added = event(3, TYPE_BLUETOOTH, OP_ADD, true, false);
        assert_eq!(Event::parse(added.encode()), added);
    }

    #[test]
    fn the_unblock_is_rfkills_change_all_for_bluetooth() {
        let bytes = Event::unblock_bluetooth().encode();
        assert_eq!(bytes[4..], [TYPE_BLUETOOTH, OP_CHANGE_ALL, 0, 0]);
    }

    #[test]
    fn any_blocked_bluetooth_radio_blocks() {
        let mut radios = Radios::default();
        radios.apply(event(0, 1, OP_ADD, true, true));
        assert_eq!(
            radios.state(true),
            Rfkill {
                soft_blocked: false,
                hard_blocked: false,
                can_unblock: true,
            }
        );

        radios.apply(event(1, TYPE_BLUETOOTH, OP_ADD, false, false));
        radios.apply(event(2, TYPE_BLUETOOTH, OP_ADD, true, false));
        assert!(radios.state(false).soft_blocked);
        assert!(!radios.state(false).hard_blocked);

        radios.apply(event(2, TYPE_BLUETOOTH, OP_CHANGE, false, true));
        assert!(!radios.state(false).soft_blocked);
        assert!(radios.state(false).hard_blocked);

        radios.apply(event(2, TYPE_BLUETOOTH, OP_DEL, false, false));
        assert_eq!(radios.state(false), Rfkill::default());
    }

    /// Waits until the device took an event; the fake sends them from a task of the runtime.
    async fn changed(device: &mut RfkillDevice) {
        std::future::poll_fn(|cx| device.poll_changed(cx))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_headless_fake_shows_its_radio_and_a_block_and_takes_the_unblock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rfkill");
        let fake = atria_headless_fakes::rfkill::Rfkill::start(&path).unwrap();
        let mut device = RfkillDevice::open(&RfkillSource::Socket(path)).unwrap();
        changed(&mut device).await;
        assert!(!device.state().soft_blocked);
        assert!(device.state().can_unblock);

        fake.set_soft_blocked(true);
        changed(&mut device).await;
        assert!(device.state().soft_blocked);

        let writer = device.writer().unwrap();
        unblock(&writer).unwrap();
        changed(&mut device).await;
        assert!(!device.state().soft_blocked);
        assert!(!fake.soft_blocked());
    }

    #[test]
    fn a_change_all_request_read_back_changes_nothing() {
        let mut radios = Radios::default();
        radios.apply(event(1, TYPE_BLUETOOTH, OP_ADD, true, false));
        radios.apply(Event::unblock_bluetooth());
        assert!(radios.state(true).soft_blocked);
    }
}
