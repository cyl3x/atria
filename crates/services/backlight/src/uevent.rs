//! Telling when backlight devices change: uevents of the `backlight` subsystem, and of the `leds`
//! subsystem for keyboard backlights, read through tokio's `AsyncFd`. What changed is read from
//! sysfs afterwards; a uevent only says that something did.
//!
//! The kernel's backlight class sends a `change` uevent on every brightness write through sysfs,
//! whoever writes (logind, brightnessctl), and when a driver reports a change made by hotkeys; and
//! `add` and `remove` uevents as devices come and go. Changes a driver makes without telling the
//! class, such as i915 following a firmware request, send nothing. The leds class sends `add` and
//! `remove` as LEDs come and go and nothing for a brightness write; only LEDs named for a keyboard
//! backlight count.

use std::fs;
#[cfg(test)]
use std::future::poll_fn;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, ready};

use atria_core::actor::PollNext;

use rustix::io::Errno;
use rustix::net::netlink::{self, SocketAddrNetlink};
use rustix::net::{AddressFamily, RecvFlags, SocketFlags, SocketType, bind, recv, socket_with};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tracing::debug;

use crate::Error;
use crate::state;

/// The netlink multicast group the kernel sends its uevents to; udev's own events, sent after its
/// rules ran, go to group 2.
const KERNEL_GROUP: u32 = 1;
/// Larger than any uevent: the kernel caps a uevent's variables at 2 KiB, and its header is the
/// action and the device's path.
const BUFFER: usize = 8192;

/// Where the service hears about backlight devices changing: uevents, one per datagram, in the
/// kernel's format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uevents {
    /// The kernel's broadcast on `NETLINK_KOBJECT_UEVENT`, what the shell uses.
    Kernel,
    /// A Unix datagram socket the service binds at this path, replacing a socket left there, for
    /// tests. Whoever sends to it plays the kernel for a fake sysfs directory, in the kernel's
    /// format after the attribute files changed:
    /// `change@/devices/…/NAME\0ACTION=change\0DEVPATH=/devices/…/NAME\0SUBSYSTEM=backlight\0`.
    Socket(PathBuf),
}

/// A socket receiving uevents.
#[derive(Debug)]
pub(crate) struct Monitor {
    socket: AsyncFd<OwnedFd>,
    buffer: Vec<u8>,
}

impl Monitor {
    /// Opens the socket. Uevents sent from then on are received, so open it before reading the
    /// state it watches.
    pub(crate) fn open(uevents: &Uevents) -> Result<Self, Error> {
        let socket = match uevents {
            Uevents::Kernel => kernel_socket(),
            Uevents::Socket(path) => bound_socket(path),
        }
        .map_err(Error::OpenMonitor)?;
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: the AsyncFd owns the descriptor, which stays open and the same until \
                      it's dropped"
        )]
        let socket =
            AsyncFd::with_interest(socket, Interest::READABLE).map_err(Error::OpenMonitor)?;
        Ok(Self {
            socket,
            buffer: vec![0; BUFFER],
        })
    }

    /// Takes every uevent waiting, so that one read of sysfs follows a burst, and is ready when
    /// one was about a backlight; uevents of other subsystems are skipped. Lost uevents (the
    /// socket's buffer overflowed) count as a change, since one of them may have been about a
    /// backlight. `Pending` keeps the waker with the socket.
    pub(crate) fn poll_changed(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        loop {
            let mut ready = ready!(self.socket.poll_read_ready(cx)).map_err(Error::Receive)?;
            let mut changed = false;
            // until the socket is empty, when try_io clears the readiness
            while let Ok(received) =
                ready.try_io(|socket| receive(socket.get_ref(), &mut self.buffer))
            {
                changed |= received.map_err(Error::Receive)?;
            }
            if changed {
                return Poll::Ready(Ok(()));
            }
        }
    }

    /// Waits for [`poll_changed`](Self::poll_changed). Cancel-safe: nothing is taken unless the
    /// call returns.
    #[cfg(test)]
    pub(crate) async fn changed(&mut self) -> Result<(), Error> {
        poll_fn(|cx| self.poll_changed(cx)).await
    }
}

impl PollNext for Monitor {
    type Item = Result<(), Error>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_changed(cx).map(Some)
    }
}

/// Receives one uevent and says whether it may be about a backlight. `WouldBlock` once the socket
/// is empty.
fn receive(socket: &OwnedFd, buffer: &mut [u8]) -> io::Result<bool> {
    match recv(socket, &mut *buffer, RecvFlags::DONTWAIT) {
        Ok((length, _untruncated)) => {
            let header = backlight_header(buffer.get(..length).unwrap_or_default());
            if let Some(header) = header {
                debug!(uevent = %String::from_utf8_lossy(header), "backlight uevent");
            }
            Ok(header.is_some())
        }
        Err(Errno::NOBUFS) => {
            debug!("uevents were lost");
            Ok(true)
        }
        Err(errno) => Err(errno.into()),
    }
}

fn kernel_socket() -> io::Result<OwnedFd> {
    let socket = socket_with(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        Some(netlink::KOBJECT_UEVENT),
    )?;
    // port 0: the kernel picks a free one
    bind(&socket, &SocketAddrNetlink::new(0, KERNEL_GROUP))?;
    Ok(socket)
}

fn bound_socket(path: &Path) -> io::Result<OwnedFd> {
    // anything else in the way makes bind fail, rather than being removed
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket()) {
        fs::remove_file(path)?;
    }
    let socket = UnixDatagram::bind(path)?;
    socket.set_nonblocking(true)?;
    Ok(OwnedFd::from(socket))
}

/// The `action@devpath` header of a uevent of the `backlight` subsystem, or of the `leds` subsystem
/// about a keyboard backlight, or `None` for any other.
///
/// A uevent is its header and then `KEY=value` variables, each ended by a zero byte.
fn backlight_header(uevent: &[u8]) -> Option<&[u8]> {
    let mut fields = uevent.split(|&byte| byte == 0);
    let header = fields.next()?;
    let subsystem = fields.find_map(|field| field.strip_prefix(b"SUBSYSTEM="))?;
    match subsystem {
        b"backlight" => Some(header),
        b"leds" => {
            // the device's name ends the path
            let name = header.rsplit(|&byte| byte == b'/').next()?;
            std::str::from_utf8(name)
                .is_ok_and(state::is_keyboard)
                .then_some(header)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::time::Duration;

    use tempfile::TempDir;
    use tokio::time::timeout;

    use super::*;

    /// What the backlight class sends after a write to `brightness` through sysfs.
    const BACKLIGHT: &[u8] =
        b"change@/devices/pci0000:00/0000:00:02.0/drm/card1/card1-eDP-1/intel_backlight\0\
        ACTION=change\0\
        DEVPATH=/devices/pci0000:00/0000:00:02.0/drm/card1/card1-eDP-1/intel_backlight\0\
        SUBSYSTEM=backlight\0\
        SOURCE=sysfs\0\
        SEQNUM=54396\0";
    /// Received from the kernel's uevent socket as a container started.
    const NETWORK: &[u8] = b"add@/devices/virtual/net/veth24e35d8\0\
        ACTION=add\0\
        DEVPATH=/devices/virtual/net/veth24e35d8\0\
        SUBSYSTEM=net\0\
        INTERFACE=veth24e35d8\0\
        IFINDEX=556\0\
        SEQNUM=54393\0";
    const KEYBOARD: &[u8] = b"add@/devices/platform/thinkpad_acpi/leds/tpacpi::kbd_backlight\0\
        ACTION=add\0\
        SUBSYSTEM=leds\0";
    const KEYBOARD_HEADER: usize =
        "add@/devices/platform/thinkpad_acpi/leds/tpacpi::kbd_backlight".len();
    const CAPSLOCK: &[u8] = b"add@/devices/pci0000:00/input/input3/input3::capslock\0\
        ACTION=add\0\
        SUBSYSTEM=leds\0";
    const A_WHILE: Duration = Duration::from_secs(5);

    #[test]
    fn a_backlight_uevent_is_recognised_by_its_subsystem() {
        assert_eq!(
            backlight_header(BACKLIGHT),
            Some(
                &b"change@/devices/pci0000:00/0000:00:02.0/drm/card1/card1-eDP-1/intel_backlight"[..]
            )
        );
        assert_eq!(backlight_header(NETWORK), None);
        assert_eq!(backlight_header(b""), None);
        assert_eq!(
            backlight_header(KEYBOARD),
            Some(&KEYBOARD[..KEYBOARD_HEADER])
        );
        assert_eq!(backlight_header(CAPSLOCK), None);
        assert_eq!(
            backlight_header(b"change@/devices/SUBSYSTEM=backlight\0SUBSYSTEM=net\0"),
            None
        );
    }

    fn socket_in(dir: &TempDir) -> (PathBuf, UnixDatagram) {
        (
            dir.path().join("uevents.sock"),
            UnixDatagram::unbound().unwrap(),
        )
    }

    #[tokio::test]
    async fn a_backlight_uevent_is_a_change_and_others_are_not() {
        let dir = TempDir::new().unwrap();
        let (path, kernel) = socket_in(&dir);
        let mut monitor = Monitor::open(&Uevents::Socket(path.clone())).unwrap();

        kernel.send_to(NETWORK, &path).unwrap();
        assert!(
            timeout(Duration::from_millis(100), monitor.changed())
                .await
                .is_err()
        );

        kernel.send_to(NETWORK, &path).unwrap();
        kernel.send_to(BACKLIGHT, &path).unwrap();
        kernel.send_to(BACKLIGHT, &path).unwrap();
        timeout(A_WHILE, monitor.changed()).await.unwrap().unwrap();
        // the burst was taken as one change
        assert!(
            timeout(Duration::from_millis(100), monitor.changed())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_socket_left_behind_is_replaced() {
        let dir = TempDir::new().unwrap();
        let (path, kernel) = socket_in(&dir);
        drop(UnixDatagram::bind(&path).unwrap());
        let mut monitor = Monitor::open(&Uevents::Socket(path.clone())).unwrap();
        kernel.send_to(BACKLIGHT, &path).unwrap();
        timeout(A_WHILE, monitor.changed()).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_file_in_the_way_is_kept_and_fails_the_monitor() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("uevents.sock");
        fs::write(&path, "precious").unwrap();
        assert_matches!(
            Monitor::open(&Uevents::Socket(path.clone())),
            Err(Error::OpenMonitor(_))
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "precious");
    }

    // receives only, and nothing here waits for a uevent: it can't change the machine
    #[tokio::test]
    async fn the_kernels_uevent_socket_opens() {
        Monitor::open(&Uevents::Kernel).unwrap();
    }
}
