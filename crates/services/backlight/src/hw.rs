//! Telling when hardware or firmware changes a keyboard backlight (Fn+Space): `poll()` on the
//! LED's `brightness_hw_changed`, through tokio's `AsyncFd`. What the brightness is now is read
//! from `brightness` afterwards; a wake only says that something changed.

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::task::{Context, Poll};

use atria_core::actor::PollNext;
use rustix::fs::{Mode, OFlags, SeekFrom, open, seek};
use rustix::io::read;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tracing::debug;

use crate::Error;
use crate::state::DeviceName;

/// The file a hardware change is announced on, in the LED's directory.
const FILE: &str = "brightness_hw_changed";

/// The keyboards' `brightness_hw_changed` files, as the items of one source.
#[derive(Debug, Default)]
pub(crate) struct Watches(pub(crate) Vec<Watch>);

impl PollNext for Watches {
    type Item = Result<(), Error>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        poll_changed(&mut self.0, cx).map(Some)
    }
}

/// One keyboard's `brightness_hw_changed`; `None` where the LED has none (nothing notifies
/// there), or where it can't be polled.
#[derive(Debug)]
pub(crate) struct Watch {
    pub(crate) name: DeviceName,
    file: Option<AsyncFd<OwnedFd>>,
}

impl Watch {
    /// Opens the LED's file under `root`, the leds class directory. A missing file is the common
    /// case and is remembered, not retried.
    pub(crate) fn open(root: &Path, name: DeviceName) -> Self {
        let file = match open_file(&root.join(&name.0).join(FILE)) {
            Ok(file) => Some(file),
            Err(error) => {
                debug!(device = %name, %error, "no hardware change is announced for the keyboard");
                None
            }
        };
        Self { name, file }
    }
}

fn open_file(path: &Path) -> io::Result<AsyncFd<OwnedFd>> {
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    // PRIORITY puts EPOLLPRI in the mask, which sysfs raises on a notify; kernfs's mask always
    // holds EPOLLIN too, which is what `poll_read_ready` takes
    #[expect(
        deprecated,
        reason = "its replacement is unsafe, which this crate denies; the condition it states \
                  holds: the AsyncFd owns the descriptor, which stays open and the same until \
                  it's dropped"
    )]
    AsyncFd::with_interest(fd, Interest::READABLE | Interest::PRIORITY)
}

/// Ready once any of the `watches` woke, all that are ready taken; `Pending` keeps the waker with
/// each file. A file that fails is dropped.
pub(crate) fn poll_changed(watches: &mut [Watch], cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
    let mut woke = false;
    for watch in watches {
        while let Some(file) = &watch.file {
            match file.poll_read_ready(cx) {
                Poll::Pending => break,
                Poll::Ready(Ok(mut ready)) => {
                    rearm(file);
                    ready.clear_ready();
                    woke = true;
                }
                Poll::Ready(Err(error)) => {
                    debug!(device = %watch.name, %error, "stopped following the keyboard's hardware changes");
                    watch.file = None;
                }
            }
        }
    }
    if woke {
        Poll::Ready(Ok(()))
    } else {
        Poll::Pending
    }
}

/// Reads the file from its start, which sysfs wants before it announces the next change; what it
/// holds isn't used, and a read that fails (`ENODATA` before the first change) changes nothing.
fn rearm(file: &AsyncFd<OwnedFd>) {
    let fd = file.get_ref();
    // a pipe, in a test, has no start to go back to
    let _start = seek(fd, SeekFrom::Start(0));
    if let Err(error) = read(fd, &mut [0; 32]) {
        debug!(%error, "the hardware-change file wasn't read");
    }
}
