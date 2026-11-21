//! Finding controllers and reading them: the device directory followed with core's `FileWatch`,
//! each node opened as it appears or becomes readable, its events read through tokio's `AsyncFd`,
//! and grabs. What the events mean is the state machine's.
//!
//! # Notes
//!
//! - **Hotplug without polling:** inotify on `/dev/input` (create, delete, attribute change,
//!   moves). devtmpfs creates a node as root before udev grants access, so a node that can't be
//!   opened is tried again on its attribute change (udev's `chmod` or ACL). A node that isn't a
//!   controller isn't opened again until it's removed. A queue overflow lists the directory again;
//!   a node that reads `ENODEV` or the end is gone.
//! - **Virtual devices are skipped** by their place in sysfs: uinput's devices are under
//!   `/sys/devices/virtual/input/`, whoever made them (Steam Input's mirrors, other programs'
//!   virtual controllers, BlueZ's AVRCP media keys). Name, `phys`, and
//!   `uniq` can't tell: Steam's mirror is named like a real Xbox pad, and BlueZ's uinput device has
//!   the adapter's address as its `phys`. A Bluetooth controller comes through uhid
//!   (`/sys/devices/virtual/misc/uhid/…`) and is real.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::{Future, poll_fn};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use atria_core::{Detail, EntryChange, FileEvent, FileWatch, FileWatchError, spawn_blocking};
use rustix::fs::{Mode, OFlags};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::description::{Axis, Description, Verdict};
use crate::event::{Decoder, RawEvent, SIZE};
use crate::{ControllerId, Error};

const DEV_INPUT: &str = "/dev/input";
const SYS_CLASS_INPUT: &str = "/sys/class/input";
/// Events taken per read: a controller's frame is a handful.
const READ_EVENTS: usize = 64;

/// Where the service finds game controllers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Controllers {
    /// The kernel's evdev nodes, `/dev/input/event*`, described through their ioctls and
    /// `/sys/class/input`, and grabbed with `EVIOCGRAB`.
    Evdev,
    /// For tests: a directory standing in for `/dev/input`, where each controller is a Unix stream
    /// socket named like a node (`event3`) that a test listens on.
    ///
    /// Its [`Description`] is JSON in a file beside it (`event3.json`), written before the socket
    /// is bound. The service connects where it would open a node and reads `struct input_event`s
    /// from the connection, in the host's layout; it writes `1` when it grabs the controller and
    /// `0` when it lets go. Closing the connection or removing the socket unplugs the controller.
    Sockets(PathBuf),
}

impl Controllers {
    /// The directory watched for controllers.
    pub(crate) fn directory(&self) -> &Path {
        match self {
            Self::Evdev => Path::new(DEV_INPUT),
            Self::Sockets(directory) => directory,
        }
    }
}

/// What the devices did since they were last asked.
#[derive(Debug)]
pub(crate) enum Change {
    Added(ControllerId, Description),
    Input(ControllerId, Vec<RawEvent>),
    Removed(ControllerId),
}

/// The controllers of one run.
#[derive(Debug)]
pub(crate) struct Devices {
    source: Controllers,
    watch: FileWatch,
    read_buffer: Vec<u8>,
    open: Vec<Open>,
    /// Nodes that aren't controllers, not opened again until they're removed.
    skipped: Vec<OsString>,
    next_id: u64,
    grab: bool,
    /// Nodes waiting for their open job, in the order they appeared.
    queued: Vec<OsString>,
    /// Nodes the running job opens. A node removed meanwhile leaves this list, and its result is
    /// dropped.
    in_flight: Vec<OsString>,
    /// Opening a node can wake a suspended device, so it never happens on the services runtime.
    job: Option<JoinHandle<Vec<Opened>>>,
}

type Opened = (OsString, io::Result<(Node, Description)>);

#[derive(Debug)]
struct Open {
    id: ControllerId,
    node_name: OsString,
    node: AsyncFd<Node>,
    decoder: Decoder,
    grabbed: bool,
}

#[derive(Debug)]
enum Node {
    Evdev(evdev::raw_stream::RawDevice),
    Socket(OwnedFd),
}

impl Devices {
    /// Watches the directory, then opens the controllers in it: their [`Change::Added`].
    pub(crate) async fn open(source: &Controllers) -> Result<(Self, Vec<Change>), Error> {
        let directory = source.directory();
        let watch_error = |source| match source {
            FileWatchError::Missing { .. } => Error::NoDirectory {
                path: directory.to_owned(),
            },
            source => Error::Watch {
                path: directory.to_owned(),
                source,
            },
        };
        let mut watch = FileWatch::new().map_err(watch_error)?;
        // ATTRIB: udev grants access to a node after it exists
        watch
            .add_entries(directory, Detail::Attributes)
            .map_err(watch_error)?;
        let mut devices = Self {
            source: source.clone(),
            watch,
            read_buffer: vec![0; READ_EVENTS * SIZE],
            open: Vec::new(),
            skipped: Vec::new(),
            next_id: 0,
            grab: false,
            queued: Vec::new(),
            in_flight: Vec::new(),
            job: None,
        };
        let mut changes = Vec::new();
        // after the watch is placed, so a node created in between isn't missed
        devices
            .rescan(&mut changes)
            .map_err(|error| list_error(directory, error))?;
        poll_fn(|cx| {
            devices.poll_opening(cx, &mut changes);
            if devices.job.is_none() && devices.queued.is_empty() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        Ok((devices, changes))
    }

    /// Takes the controllers exclusively, or gives them back; controllers that come later follow.
    /// A grab another program holds already is logged and left to it.
    pub(crate) fn set_grab(&mut self, grab: bool) {
        self.grab = grab;
        for pad in &mut self.open {
            set_grab(pad, grab);
        }
    }

    /// Takes everything the controllers did since the last poll: pending until they came, went,
    /// or sent events. What is read is returned by the poll that reads it.
    pub(crate) fn poll_changes(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Vec<Change>, Error>> {
        let mut changes = Vec::new();
        let mut index = 0;
        while let Some(pad) = self.open.get_mut(index) {
            let mut events = Vec::new();
            let read = poll_pad(pad, cx, &mut self.read_buffer, &mut events);
            if !events.is_empty() {
                changes.push(Change::Input(pad.id, events));
            }
            match read {
                Ok(()) => index += 1,
                Err(error) => {
                    let pad = self.open.remove(index);
                    debug!(node = ?pad.node_name, %error, "controller gone");
                    changes.push(Change::Removed(pad.id));
                    release(pad);
                }
            }
        }
        if let Err(error) = self.poll_watch(cx, &mut changes) {
            return Poll::Ready(Err(error));
        }
        self.poll_opening(cx, &mut changes);
        if changes.is_empty() {
            Poll::Pending
        } else {
            Poll::Ready(Ok(changes))
        }
    }

    fn poll_watch(&mut self, cx: &mut Context<'_>, changes: &mut Vec<Change>) -> Result<(), Error> {
        loop {
            let event = match self.watch.poll_event(cx) {
                Poll::Pending => return Ok(()),
                Poll::Ready(event) => event.map_err(|source| Error::Watch {
                    path: self.source.directory().to_owned(),
                    source,
                })?,
            };
            match event {
                FileEvent::Lost => {
                    debug!("inotify events were lost, listing the directory again");
                    self.rescan(changes)
                        .map_err(|error| list_error(self.source.directory(), error))?;
                }
                FileEvent::Ended { .. } => {
                    return Err(Error::NoDirectory {
                        path: self.source.directory().to_owned(),
                    });
                }
                FileEvent::Entry { name, change, .. } if is_node(&name) => {
                    if change == EntryChange::Removed {
                        self.forget(&name, changes);
                    } else {
                        // created, or its permissions changed: udev grants access after creation
                        self.queue(name);
                    }
                }
                FileEvent::Entry { .. } => {}
            }
        }
    }

    /// Opens every node not open or skipped, and forgets those that are gone.
    fn rescan(&mut self, changes: &mut Vec<Change>) -> io::Result<()> {
        let mut present = Vec::new();
        for entry in fs::read_dir(self.source.directory())? {
            let name = entry?.file_name();
            if is_node(&name) {
                present.push(name);
            }
        }
        let gone: Vec<OsString> = self
            .open
            .iter()
            .map(|pad| pad.node_name.clone())
            .chain(self.skipped.iter().cloned())
            .filter(|name| !present.contains(name))
            .collect();
        for name in gone {
            self.forget(&name, changes);
        }
        for name in present {
            self.queue(name);
        }
        Ok(())
    }

    /// Queues a node for an open job. A node whose job is running is queued too: its open may have
    /// failed before udev granted access, and the change that grants it must not be lost.
    fn queue(&mut self, name: OsString) {
        if !self.skipped.contains(&name)
            && !self.open.iter().any(|pad| pad.node_name == name)
            && !self.queued.contains(&name)
        {
            self.queued.push(name);
        }
    }

    /// Takes the nodes the finished job opened, and starts the next job while nodes are queued.
    fn poll_opening(&mut self, cx: &mut Context<'_>, changes: &mut Vec<Change>) {
        loop {
            if let Some(job) = &mut self.job {
                let Poll::Ready(result) = Pin::new(job).poll(cx) else {
                    return;
                };
                self.job = None;
                match result {
                    Ok(opened) => {
                        for (name, result) in opened {
                            if let Some(index) = self.in_flight.iter().position(|n| *n == name) {
                                self.in_flight.swap_remove(index);
                                self.adopt(&name, result, changes);
                            } else {
                                release(result);
                            }
                        }
                    }
                    Err(error) => {
                        warn!(%error, "opening controllers failed");
                        let lost = std::mem::take(&mut self.in_flight);
                        for name in lost {
                            self.queue(name);
                        }
                    }
                }
            }
            // a change that came during a job may name a node that job opened since
            let (open, skipped) = (&self.open, &self.skipped);
            self.queued.retain(|name| {
                !skipped.contains(name) && !open.iter().any(|pad| pad.node_name == *name)
            });
            if self.queued.is_empty() {
                return;
            }
            self.in_flight = std::mem::take(&mut self.queued);
            let names = self.in_flight.clone();
            let source = self.source.clone();
            self.job = Some(spawn_blocking(move || {
                names
                    .into_iter()
                    .map(|name| {
                        let opened = match &source {
                            Controllers::Evdev => open_evdev(&name),
                            Controllers::Sockets(directory) => open_socket(directory, &name),
                        };
                        (name, opened)
                    })
                    .collect()
            }));
        }
    }

    fn adopt(
        &mut self,
        name: &OsStr,
        opened: io::Result<(Node, Description)>,
        changes: &mut Vec<Change>,
    ) {
        let (node, description) = match opened {
            Ok(opened) => opened,
            // usually no access (yet: udev grants it after the node appears), or gone again
            Err(error) => {
                debug!(node = ?name, %error, "can't open, waiting for a change");
                return;
            }
        };
        let verdict = description.verdict();
        if verdict != Verdict::Controller {
            debug!(node = ?name, device = description.name, ?verdict, "skipped");
            self.skipped.push(name.to_owned());
            release(node);
            return;
        }
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: the AsyncFd owns the node, whose descriptor stays open and the same \
                      until it's dropped"
        )]
        let node = match AsyncFd::with_interest(node, Interest::READABLE) {
            Ok(node) => node,
            Err(error) => {
                warn!(node = ?name, %error, "can't follow a controller");
                return;
            }
        };
        self.next_id += 1;
        let id = ControllerId(self.next_id);
        debug!(
            node = ?name,
            id = id.0,
            device = description.name,
            phys = description.phys,
            uniq = description.uniq,
            driver = description.driver,
            "controller"
        );
        let mut pad = Open {
            id,
            node_name: name.to_owned(),
            node,
            decoder: Decoder::default(),
            grabbed: false,
        };
        if self.grab {
            // logged; no call is waiting for a controller that comes later
            set_grab(&mut pad, true);
        }
        self.open.push(pad);
        changes.push(Change::Added(id, description));
    }

    fn forget(&mut self, name: &OsStr, changes: &mut Vec<Change>) {
        self.queued.retain(|queued| queued != name);
        self.in_flight.retain(|in_flight| in_flight != name);
        self.skipped.retain(|skipped| skipped != name);
        if let Some(index) = self.open.iter().position(|pad| pad.node_name == name) {
            let pad = self.open.remove(index);
            debug!(node = ?name, "controller removed");
            changes.push(Change::Removed(pad.id));
            release(pad);
        }
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        release(std::mem::take(&mut self.open));
    }
}

/// Drops `value` on the blocking pool. Closing an evdev node can wait for the kernel (the last
/// close of a Bluetooth controller's node runs the driver's `close` under the device's mutex), so
/// it never happens on the services runtime. Without a runtime it drops here.
fn release<T: Send + 'static>(value: T) {
    if Handle::try_current().is_ok() {
        drop(spawn_blocking(move || drop(value)));
    } else {
        drop(value);
    }
}

/// A directory that can't be listed: gone, or not readable.
fn list_error(directory: &Path, source: io::Error) -> Error {
    match source.kind() {
        io::ErrorKind::NotFound => Error::NoDirectory {
            path: directory.to_owned(),
        },
        _ => Error::List {
            path: directory.to_owned(),
            source,
        },
    }
}

/// Reads what the controller has, until it would block. An error or the end means it's gone.
fn poll_pad(
    pad: &mut Open,
    cx: &mut Context<'_>,
    buffer: &mut [u8],
    events: &mut Vec<RawEvent>,
) -> io::Result<()> {
    let Open { node, decoder, .. } = pad;
    loop {
        let mut ready = match node.poll_read_ready(cx) {
            Poll::Pending => return Ok(()),
            Poll::Ready(ready) => ready?,
        };
        loop {
            match ready.try_io(|node| read(node.get_ref(), buffer)) {
                Ok(Ok(0)) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(Ok(length)) => decoder.push(buffer.get(..length).unwrap_or_default(), events),
                Ok(Err(error)) => return Err(error),
                // readiness cleared: poll again so the waker is registered
                Err(_would_block) => break,
            }
        }
    }
}

fn read(node: &Node, buffer: &mut [u8]) -> io::Result<usize> {
    Ok(rustix::io::read(node, buffer)?)
}

/// Takes the controller exclusively, or gives it back; a failure is logged.
fn set_grab(pad: &mut Open, grab: bool) {
    if pad.grabbed == grab {
        return;
    }
    let result = match pad.node.get_mut() {
        Node::Evdev(device) if grab => device.grab(),
        Node::Evdev(device) => device.ungrab(),
        Node::Socket(socket) => rustix::io::write(&*socket, if grab { b"1" } else { b"0" })
            .map(drop)
            .map_err(io::Error::from),
    };
    match result {
        Ok(()) => pad.grabbed = grab,
        Err(error) => {
            warn!(node = ?pad.node_name, grab, %error, "can't change the controller's grab");
        }
    }
}

/// `eventN`, as evdev names its nodes.
fn is_node(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("event"))
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn open_evdev(name: &OsStr) -> io::Result<(Node, Description)> {
    let fd = rustix::fs::open(
        Path::new(DEV_INPUT).join(name),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let device = evdev::raw_stream::RawDevice::from_fd(fd)?;
    let class = Path::new(SYS_CLASS_INPUT).join(name);
    let driver = fs::canonicalize(class.join("device/device/driver"))
        .ok()
        .and_then(|driver| Some(driver.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let description = Description {
        name: device.name().unwrap_or_default().to_owned(),
        phys: device.physical_path().unwrap_or_default().to_owned(),
        uniq: device.unique_name().unwrap_or_default().to_owned(),
        sysfs: fs::canonicalize(class.join("device")).unwrap_or_default(),
        driver,
        vendor: device.input_id().vendor(),
        keys: device
            .supported_keys()
            .map(|keys| keys.iter().map(|key| key.0).collect())
            .unwrap_or_default(),
        axes: device
            .get_absinfo()?
            .map(|(axis, info)| Axis {
                code: axis.0,
                min: info.minimum(),
                max: info.maximum(),
                flat: info.flat(),
            })
            .collect(),
    };
    Ok((Node::Evdev(device), description))
}

fn open_socket(directory: &Path, name: &OsStr) -> io::Result<(Node, Description)> {
    let mut description_file = directory.join(name).into_os_string();
    description_file.push(".json");
    let description: Description =
        serde_json::from_slice(&fs::read(description_file)?).map_err(io::Error::other)?;
    let socket = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    // a Unix socket connects at once, or fails with a full backlog rather than blocking
    rustix::net::connect(&socket, &SocketAddrUnix::new(directory.join(name))?)?;
    Ok((Node::Socket(socket), description))
}

/// Resolves once `directory` exists: at once, or when it's created.
pub(crate) async fn wait_for_directory(directory: &Path) -> Result<(), Error> {
    let watch_error = |source| Error::Watch {
        path: directory.to_owned(),
        source,
    };
    let mut watch = FileWatch::new().map_err(watch_error)?;
    watch
        .add_name(directory, Detail::Names)
        .map_err(watch_error)?;
    // checked after the watch is placed, so a directory created in between isn't missed
    if directory.is_dir() {
        return Ok(());
    }
    watch.changed().await.map_err(watch_error)
}

impl AsFd for Node {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Evdev(device) => device.as_fd(),
            Self::Socket(socket) => socket.as_fd(),
        }
    }
}

impl AsRawFd for Node {
    fn as_raw_fd(&self) -> RawFd {
        self.as_fd().as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn release_drops_off_the_calling_thread() {
        struct Probe(std::sync::mpsc::Sender<std::thread::ThreadId>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let _sent = self.0.send(std::thread::current().id());
            }
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        release(Probe(sender));
        let dropped_on =
            spawn_blocking(move || receiver.recv_timeout(std::time::Duration::from_secs(5)))
                .await
                .ok()
                .and_then(Result::ok);
        assert!(dropped_on.is_some_and(|thread| thread != std::thread::current().id()));
    }

    #[test]
    fn only_evdev_node_names_are_nodes() {
        assert!(is_node(OsStr::new("event0")));
        assert!(is_node(OsStr::new("event123")));
        for other in ["event", "event3.json", "mouse0", "js0", "by-path", "eventx"] {
            assert!(!is_node(OsStr::new(other)), "{other}");
        }
    }
}
