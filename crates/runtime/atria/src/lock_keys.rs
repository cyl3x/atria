//! The lock keys' state from the keyboards' event devices.
//!
//! The compositor tells Caps Lock and Num Lock only to the window that has the keyboard, and no
//! compositor IPC has an event for them. The kernel does: a keyboard's LEDs follow the locks, and
//! its event device reports each change. Where the user can read `/dev/input/event*` (usually the
//! `input` group), the shell follows those LEDs; where not, nothing here runs and the locks stay
//! as the compositor reports them.
//!
//! # Notes
//!
//! - **A keyboard** is any node whose LED bits include Caps Lock or Num Lock, a virtual one too:
//!   a key remapper grabs the real keyboard and its uinput keyboard gets the LEDs. Opened
//!   read-only, never grabbed. A lock is on while any keyboard's LED is on.
//! - **Hotplug without polling:** inotify on `/dev/input`. A node that can't be opened is tried
//!   again on its attribute change (udev grants access after the node exists), also when that
//!   change arrives while the open runs; a node that isn't a keyboard is not opened again until it
//!   is removed. Opening can wake a suspended device, so it runs on the blocking pool.
//! - **Typing:** a key press is events the reader has to read, as the kernel can't filter them
//!   (`EVIOCSMASK` is an `unsafe` ioctl the `evdev` crate lacks). Each frame is one wakeup and one
//!   `read`, scanned for LED events and dropped at once.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString, c_long};
use std::io;
use std::mem::size_of;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};

use atria_core::{Detail, EntryChange, FileEvent, FileWatch, spawn_blocking};
use atria_wayland::KeyLocks;
use evdev::raw_stream::RawDevice;
use evdev::{AttributeSet, AttributeSetRef, LedCode};
use rustix::fs::{Mode, OFlags};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::commands::{Command, Commands};

const DEV_INPUT: &str = "/dev/input";
/// Replaces `/dev/input` in tests.
const KEYBOARDS: &str = "ATRIA_TEST_KEYBOARDS";

const EV_SYN: u16 = 0x00;
const EV_LED: u16 = 0x11;
const SYN_DROPPED: u16 = 3;
const LED_NUML: u16 = 0;
const LED_CAPSL: u16 = 1;

/// The timestamp of a `struct input_event`: two `long`s.
const TIME: usize = 2 * size_of::<c_long>();
/// One `struct input_event`: the timestamp, then type, code and value.
const SIZE: usize = TIME + 8;
/// Events taken per read: a key's frame is a handful.
const READ_EVENTS: usize = 64;

/// Follows the keyboards on the services runtime until `token` ends, telling the UI thread their
/// locks when they change.
pub(crate) fn start(
    runtime: &tokio::runtime::Handle,
    token: CancellationToken,
    commands: Commands,
) {
    let directory =
        std::env::var_os(KEYBOARDS).map_or_else(|| PathBuf::from(DEV_INPUT), PathBuf::from);
    runtime.spawn(follow(directory, token, move |locks| {
        commands.send(Command::KeyLocks(locks));
    }));
}

/// The LEDs of the open keyboards, by node.
#[derive(Debug, Default)]
struct Keyboards(HashMap<OsString, KeyLocks>);

impl Keyboards {
    fn set(&mut self, node: OsString, leds: KeyLocks) {
        self.0.insert(node, leds);
    }

    fn remove(&mut self, node: &OsStr) {
        self.0.remove(node);
    }

    /// A lock is on while any keyboard's LED is; `None` while no keyboard is known.
    fn locks(&self) -> Option<KeyLocks> {
        if self.0.is_empty() {
            return None;
        }
        Some(KeyLocks {
            caps_lock: self.0.values().any(|leds| leds.caps_lock),
            num_lock: self.0.values().any(|leds| leds.num_lock),
        })
    }
}

/// What a node's reader tells the follower.
#[derive(Debug)]
enum Report {
    /// A keyboard, with its LEDs now.
    Keyboard(KeyLocks),
    /// Not a keyboard.
    NotKeyboard,
    /// Not opened, usually for lack of access.
    Unopened(io::Error),
    /// Closed or removed.
    Gone,
}

#[derive(Debug)]
struct Message {
    node: OsString,
    /// The reader's, so a report of one that was replaced is ignored.
    id: u64,
    report: Report,
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Opening,
    Reading,
    Skipped,
    Failed,
}

#[derive(Debug)]
struct Slot {
    id: u64,
    phase: Phase,
    /// A change of the node came while it opened: it may have been what grants access.
    changed: bool,
    cancel: CancellationToken,
}

struct Follower<P> {
    directory: PathBuf,
    slots: HashMap<OsString, Slot>,
    keyboards: Keyboards,
    published: Option<KeyLocks>,
    next_id: u64,
    messages: mpsc::UnboundedSender<Message>,
    token: CancellationToken,
    publish: P,
}

impl<P: FnMut(KeyLocks)> Follower<P> {
    fn on_entry(&mut self, name: OsString, change: EntryChange) {
        if !is_node(&name) {
            return;
        }
        if change == EntryChange::Removed {
            self.forget(&name);
            return;
        }
        match self.slots.get_mut(&name) {
            None => self.open(name),
            Some(slot) if slot.phase == Phase::Failed => self.open(name),
            Some(slot) => slot.changed = true,
        }
    }

    /// Opens the nodes in the directory that aren't followed, and forgets those that are gone.
    fn rescan(&mut self) -> io::Result<()> {
        let mut present = Vec::new();
        for entry in std::fs::read_dir(&self.directory)? {
            let name = entry?.file_name();
            if is_node(&name) {
                present.push(name);
            }
        }
        let gone: Vec<OsString> = self
            .slots
            .keys()
            .filter(|name| !present.contains(name))
            .cloned()
            .collect();
        for name in gone {
            self.forget(&name);
        }
        for name in present {
            if !self.slots.contains_key(&name) {
                self.open(name);
            }
        }
        Ok(())
    }

    fn open(&mut self, node: OsString) {
        self.next_id += 1;
        let id = self.next_id;
        let cancel = self.token.child_token();
        tokio::spawn(read_node(
            self.directory.join(&node),
            node.clone(),
            id,
            self.messages.clone(),
            cancel.clone(),
        ));
        self.slots.insert(
            node,
            Slot {
                id,
                phase: Phase::Opening,
                changed: false,
                cancel,
            },
        );
    }

    fn forget(&mut self, node: &OsStr) {
        if let Some(slot) = self.slots.remove(node) {
            slot.cancel.cancel();
        }
        self.keyboards.remove(node);
    }

    fn on_message(&mut self, message: Message) {
        let Message { node, id, report } = message;
        let Some(slot) = self.slots.get_mut(&node).filter(|slot| slot.id == id) else {
            return;
        };
        match report {
            Report::Keyboard(leds) => {
                debug!(?node, ?leds, "keyboard");
                slot.phase = Phase::Reading;
                self.keyboards.set(node, leds);
            }
            Report::NotKeyboard => slot.phase = Phase::Skipped,
            Report::Unopened(error) if slot.changed => {
                debug!(?node, %error, "can't open, trying again after the change");
                self.open(node);
            }
            Report::Unopened(error) => {
                debug!(?node, %error, "can't open, waiting for a change");
                slot.phase = Phase::Failed;
            }
            Report::Gone => {
                debug!(?node, "keyboard gone");
                self.slots.remove(&node);
                self.keyboards.remove(&node);
            }
        }
    }

    /// Tells the UI thread the locks when they differ from the last told.
    fn publish(&mut self) {
        let locks = self.keyboards.locks();
        if locks.is_some() && locks != self.published {
            self.published = locks;
            if let Some(locks) = locks {
                (self.publish)(locks);
            }
        }
    }
}

/// Follows `directory` until `token` ends. Nothing is told while no keyboard can be read.
async fn follow(directory: PathBuf, token: CancellationToken, publish: impl FnMut(KeyLocks)) {
    let mut watch = match FileWatch::new() {
        Ok(watch) => watch,
        Err(error) => {
            debug!(%error, "lock keys: no inotify");
            return;
        }
    };
    // before the listing, so a node created in between isn't missed
    if let Err(error) = watch.add_entries(&directory, Detail::Attributes) {
        debug!(%error, "lock keys: no device directory to watch");
        return;
    }
    let (messages, mut incoming) = mpsc::unbounded_channel();
    let mut follower = Follower {
        directory,
        slots: HashMap::new(),
        keyboards: Keyboards::default(),
        published: None,
        next_id: 0,
        messages,
        token: token.clone(),
        publish,
    };
    if let Err(error) = follower.rescan() {
        debug!(%error, "lock keys: the device directory can't be listed");
        return;
    }
    loop {
        tokio::select! {
            () = token.cancelled() => return,
            event = watch.event() => match event {
                Ok(FileEvent::Entry { name, change, .. }) => follower.on_entry(name, change),
                Ok(FileEvent::Lost) => {
                    if let Err(error) = follower.rescan() {
                        debug!(%error, "lock keys: the device directory can't be listed");
                        return;
                    }
                }
                Ok(FileEvent::Ended { .. }) => return,
                Err(error) => {
                    warn!(%error, "lock keys: the device directory isn't watched any more");
                    return;
                }
            },
            Some(message) = incoming.recv() => follower.on_message(message),
        }
        follower.publish();
    }
}

/// Opens one node, reports what it is, and reads its LEDs until it's gone or `cancel` ends.
async fn read_node(
    path: PathBuf,
    node: OsString,
    id: u64,
    messages: mpsc::UnboundedSender<Message>,
    cancel: CancellationToken,
) {
    let tell = |report| {
        // the follower has ended
        let _ended = messages.send(Message {
            node: node.clone(),
            id,
            report,
        });
    };
    let opened = spawn_blocking(move || open_keyboard(&path)).await;
    let (device, start) = match opened {
        Ok(Ok(Some(opened))) => opened,
        Ok(Ok(None)) => return tell(Report::NotKeyboard),
        Ok(Err(error)) => return tell(Report::Unopened(error)),
        Err(error) => return tell(Report::Unopened(io::Error::other(error))),
    };
    #[expect(
        deprecated,
        reason = "its replacement is unsafe, which this crate denies; the condition it states \
                  holds: the AsyncFd owns the device, whose descriptor stays open and the same \
                  until it's dropped"
    )]
    let device = match AsyncFd::with_interest(device, Interest::READABLE) {
        Ok(device) => device,
        Err(error) => return tell(Report::Unopened(error)),
    };
    if cancel.is_cancelled() {
        return release(device);
    }
    tell(Report::Keyboard(start));
    let ended = tokio::select! {
        () = cancel.cancelled() => None,
        result = read_leds(&device, start, |device| Ok(led_state(&device.get_led_state()?)), |leds| {
            tell(Report::Keyboard(leds));
        }) => Some(result),
    };
    release(device);
    if let Some(result) = ended {
        if let Err(error) = result {
            debug!(?node, %error, "keyboard read ended");
        }
        tell(Report::Gone);
    }
}

/// Closing a node can wait for the kernel, so it never happens on the services runtime.
fn release<T: Send + 'static>(value: T) {
    drop(spawn_blocking(move || drop(value)));
}

/// The node as a keyboard with its LEDs, `None` when it has neither lock's LED.
fn open_keyboard(path: &Path) -> io::Result<Option<(RawDevice, KeyLocks)>> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let device = RawDevice::from_fd(fd)?;
    if !is_keyboard(device.supported_leds()) {
        return Ok(None);
    }
    let leds = led_state(&device.get_led_state()?);
    Ok(Some((device, leds)))
}

fn is_keyboard(leds: Option<&AttributeSetRef<LedCode>>) -> bool {
    leds.is_some_and(|leds| leds.contains(LedCode::LED_CAPSL) || leds.contains(LedCode::LED_NUML))
}

fn led_state(leds: &AttributeSet<LedCode>) -> KeyLocks {
    KeyLocks {
        caps_lock: leds.contains(LedCode::LED_CAPSL),
        num_lock: leds.contains(LedCode::LED_NUML),
    }
}

/// Reads `node` until it fails or ends, calling `report` when the LEDs changed. `resync` reads
/// them from the device after the kernel dropped events.
async fn read_leds<F: AsFd + AsRawFd>(
    node: &AsyncFd<F>,
    mut leds: KeyLocks,
    resync: impl Fn(&F) -> io::Result<KeyLocks>,
    mut report: impl FnMut(KeyLocks),
) -> io::Result<()> {
    let mut buffer = [0_u8; READ_EVENTS * SIZE];
    loop {
        let mut ready = node.readable().await?;
        let read = ready
            .try_io(|node| rustix::io::read(node.get_ref(), &mut buffer).map_err(io::Error::from));
        let length = match read {
            Ok(Ok(0)) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(result) => result?,
            Err(_would_block) => continue,
        };
        let seen = buffer.get(..length).unwrap_or_default();
        let mut now = leds;
        if scan(seen, &mut now) {
            now = resync(node.get_ref())?;
        }
        if now != leds {
            leds = now;
            report(leds);
        }
        // a short read drained the node; the next event wakes the task again
        if length < buffer.len() {
            ready.clear_ready();
        }
    }
}

/// Applies the LED events in `bytes` (whole `struct input_event`s) to `leds`; keys and the rest
/// are skipped. Returns whether the kernel dropped events, so `leds` can't be trusted.
fn scan(bytes: &[u8], leds: &mut KeyLocks) -> bool {
    let mut dropped = false;
    for record in bytes.as_chunks::<SIZE>().0 {
        let Some([k0, k1, c0, c1, v0, v1, v2, v3]) = record
            .get(TIME..)
            .and_then(|body| <[u8; 8]>::try_from(body).ok())
        else {
            continue;
        };
        let value = i32::from_ne_bytes([v0, v1, v2, v3]) != 0;
        match (u16::from_ne_bytes([k0, k1]), u16::from_ne_bytes([c0, c1])) {
            (EV_LED, LED_CAPSL) => leds.caps_lock = value,
            (EV_LED, LED_NUML) => leds.num_lock = value,
            (EV_SYN, SYN_DROPPED) => dropped = true,
            _ => {}
        }
    }
    dropped
}

/// `eventN`, as evdev names its nodes.
fn is_node(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("event"))
        .is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;

    const CAPS: KeyLocks = KeyLocks {
        caps_lock: true,
        num_lock: false,
    };
    const NUM: KeyLocks = KeyLocks {
        caps_lock: false,
        num_lock: true,
    };

    fn event(kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut bytes = vec![0; TIME];
        bytes.extend_from_slice(&kind.to_ne_bytes());
        bytes.extend_from_slice(&code.to_ne_bytes());
        bytes.extend_from_slice(&value.to_ne_bytes());
        bytes
    }

    fn name(node: &str) -> OsString {
        node.into()
    }

    #[test]
    fn a_lock_is_on_while_any_keyboard_has_it_on() {
        let mut keyboards = Keyboards::default();
        assert_eq!(keyboards.locks(), None, "no keyboard, no state");
        keyboards.set(name("event3"), CAPS);
        keyboards.set(name("event7"), NUM);
        assert_eq!(
            keyboards.locks(),
            Some(KeyLocks {
                caps_lock: true,
                num_lock: true
            })
        );
        keyboards.set(name("event3"), KeyLocks::default());
        assert_eq!(keyboards.locks(), Some(NUM));
        keyboards.remove(OsStr::new("event7"));
        assert_eq!(keyboards.locks(), Some(KeyLocks::default()));
        keyboards.remove(OsStr::new("event3"));
        assert_eq!(keyboards.locks(), None);
    }

    #[test]
    fn a_node_is_a_keyboard_by_its_lock_leds_whatever_made_it() {
        assert!(!is_keyboard(None), "a mouse has no LED bits");
        let mut leds = AttributeSet::<LedCode>::new();
        assert!(!is_keyboard(Some(&leds)));
        leds.insert(LedCode::LED_SCROLLL);
        assert!(
            !is_keyboard(Some(&leds)),
            "Scroll Lock alone is no lock key"
        );
        leds.insert(LedCode::LED_NUML);
        assert!(
            is_keyboard(Some(&leds)),
            "a remapper's uinput keyboard looks the same"
        );
        let mut caps = AttributeSet::<LedCode>::new();
        caps.insert(LedCode::LED_CAPSL);
        assert!(is_keyboard(Some(&caps)));
        assert_eq!(led_state(&caps), CAPS);
    }

    #[test]
    fn only_led_events_change_the_state() {
        let mut bytes = Vec::new();
        for (kind, code, value) in [
            (0x01, 30, 1),
            (EV_LED, LED_CAPSL, 1),
            (0x04, 4, 30),
            (EV_SYN, 0, 0),
        ] {
            bytes.extend(event(kind, code, value));
        }
        let mut leds = KeyLocks::default();
        assert!(!scan(&bytes, &mut leds));
        assert_eq!(leds, CAPS);
        let mut off = event(EV_LED, LED_CAPSL, 0);
        off.extend(event(EV_LED, LED_NUML, 1));
        off.extend(event(EV_SYN, SYN_DROPPED, 0));
        assert!(scan(&off, &mut leds), "dropped events are reported");
        assert_eq!(leds, NUM);
        assert!(
            !scan(&bytes[..SIZE - 1], &mut leds),
            "a partial event is skipped"
        );
    }

    #[tokio::test]
    async fn a_directory_where_nothing_opens_tells_nothing() {
        let directory = tempfile::tempdir().expect("directory");
        // regular files open but answer no ioctl; the rest are not nodes
        for node in ["event0", "event1", "mouse0", "event2.json"] {
            std::fs::write(directory.path().join(node), b"").expect("file");
        }
        let told = Arc::new(Mutex::new(Vec::new()));
        let token = CancellationToken::new();
        let task = tokio::spawn(follow(directory.path().to_owned(), token.clone(), {
            let told = Arc::clone(&told);
            move |locks| told.lock().expect("lock").push(locks)
        }));
        tokio::time::sleep(Duration::from_millis(300)).await;
        // a node that appears later is tried too
        std::fs::write(directory.path().join("event9"), b"").expect("file");
        tokio::time::sleep(Duration::from_millis(300)).await;
        token.cancel();
        task.await.expect("the follower ends");
        assert!(told.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn a_missing_directory_ends_the_follower() {
        let directory = tempfile::tempdir().expect("directory");
        let missing = directory.path().join("input");
        follow(missing, CancellationToken::new(), |_| panic!("told")).await;
    }

    type Told = Arc<Mutex<Vec<KeyLocks>>>;

    /// The pieces of a follower with no devices, for driving its bookkeeping.
    fn follower() -> (Follower<impl FnMut(KeyLocks)>, Told) {
        let told = Arc::new(Mutex::new(Vec::new()));
        let (messages, _incoming) = mpsc::unbounded_channel();
        let follower = Follower {
            directory: PathBuf::new(),
            slots: HashMap::new(),
            keyboards: Keyboards::default(),
            published: None,
            next_id: 0,
            messages,
            token: CancellationToken::new(),
            publish: {
                let told = Arc::clone(&told);
                move |locks| told.lock().expect("lock").push(locks)
            },
        };
        (follower, told)
    }

    fn slot(follower: &mut Follower<impl FnMut(KeyLocks)>, node: &str, id: u64) {
        follower.next_id = follower.next_id.max(id);
        follower.slots.insert(
            name(node),
            Slot {
                id,
                phase: Phase::Opening,
                changed: false,
                cancel: CancellationToken::new(),
            },
        );
    }

    fn report(follower: &mut Follower<impl FnMut(KeyLocks)>, node: &str, id: u64, report: Report) {
        follower.on_message(Message {
            node: name(node),
            id,
            report,
        });
        follower.publish();
    }

    #[test]
    fn keyboards_coming_and_going_tell_the_union_once_per_change() {
        let (mut follower, told) = follower();
        slot(&mut follower, "event3", 1);
        slot(&mut follower, "event7", 2);
        report(
            &mut follower,
            "event3",
            1,
            Report::Keyboard(KeyLocks::default()),
        );
        report(&mut follower, "event7", 2, Report::NotKeyboard);
        report(&mut follower, "event3", 1, Report::Keyboard(CAPS));
        report(&mut follower, "event3", 1, Report::Keyboard(CAPS));
        report(&mut follower, "event3", 9, Report::Keyboard(NUM));
        report(&mut follower, "event3", 1, Report::Gone);
        assert_eq!(
            *told.lock().expect("lock"),
            [KeyLocks::default(), CAPS],
            "the last keyboard's going tells nothing, and a replaced reader is ignored"
        );
    }

    #[tokio::test]
    async fn a_node_is_opened_again_after_a_change_but_not_after_a_skip() {
        let (mut follower, _told) = follower();
        follower.directory = PathBuf::from("/nonexistent");
        slot(&mut follower, "event3", 1);
        report(
            &mut follower,
            "event3",
            1,
            Report::Unopened(io::ErrorKind::PermissionDenied.into()),
        );
        assert_eq!(
            follower.slots.get(&name("event3")).map(|s| &s.phase),
            Some(&Phase::Failed)
        );
        follower.on_entry(name("event3"), EntryChange::Changed);
        assert_eq!(
            follower.slots.get(&name("event3")).map(|s| s.id),
            Some(1 + 1),
            "opened again"
        );
        // a change while it opens is not lost
        follower.on_entry(name("event3"), EntryChange::Changed);
        let id = follower.slots.get(&name("event3")).map_or(0, |s| s.id);
        report(
            &mut follower,
            "event3",
            id,
            Report::Unopened(io::ErrorKind::PermissionDenied.into()),
        );
        assert!(
            follower
                .slots
                .get(&name("event3"))
                .is_some_and(|s| s.id > id),
            "tried again"
        );
        let id = follower.slots.get(&name("event3")).map_or(0, |s| s.id);
        report(&mut follower, "event3", id, Report::NotKeyboard);
        follower.on_entry(name("event3"), EntryChange::Changed);
        assert_eq!(
            follower.slots.get(&name("event3")).map(|s| s.id),
            Some(id),
            "skipped stays"
        );
        follower.on_entry(name("event3"), EntryChange::Removed);
        assert!(follower.slots.is_empty());
    }

    /// A node that counts its reads.
    struct Counting(UnixStream, std::cell::Cell<usize>);

    impl AsFd for Counting {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.1.set(self.1.get() + 1);
            self.0.as_fd()
        }
    }

    impl AsRawFd for Counting {
        fn as_raw_fd(&self) -> std::os::fd::RawFd {
            self.0.as_raw_fd()
        }
    }

    /// Typing cost: the reads and thread CPU time a recorded stream of keystrokes takes, with a
    /// writer that lets the reader run after each frame. Prints the numbers (`--nocapture`).
    #[tokio::test(flavor = "current_thread")]
    async fn typing_costs_one_read_per_frame() {
        use rustix::time::{ClockId, clock_gettime};
        use std::io::Write;

        const FRAMES: usize = 20_000;
        let (writer, reader) = UnixStream::pair().expect("pair");
        reader.set_nonblocking(true).expect("nonblocking");
        // a press: scan code, key down, sync; a release: scan code, key up, sync
        let mut frame = event(0x04, 4, 30);
        frame.extend(event(0x01, 30, 1));
        frame.extend(event(EV_SYN, 0, 0));
        #[expect(deprecated, reason = "as in the reader")]
        let node = AsyncFd::with_interest(Counting(reader, 0.into()), Interest::READABLE)
            .expect("registered");
        let before = clock_gettime(ClockId::ThreadCPUTime);
        let (told, wakeups) = {
            let mut writer = writer;
            writer.set_nonblocking(true).expect("nonblocking");
            let events = tokio::spawn(async move {
                for _ in 0..FRAMES {
                    writer.write_all(&frame).expect("written");
                    tokio::task::yield_now().await;
                }
                // an LED event ends the stream's tail
                writer
                    .write_all(&event(EV_LED, LED_CAPSL, 1))
                    .expect("written");
                // keep the end open until the reader has read it
                tokio::time::sleep(Duration::from_millis(50)).await;
            });
            let mut told = Vec::new();
            let read = tokio::time::timeout(
                Duration::from_millis(500),
                read_leds(
                    &node,
                    KeyLocks::default(),
                    |_| Ok(KeyLocks::default()),
                    |leds| {
                        told.push(leds);
                    },
                ),
            );
            let _ended = read.await;
            events.await.expect("writer");
            (told, node.get_ref().1.get())
        };
        let after = clock_gettime(ClockId::ThreadCPUTime);
        let nanos =
            (after.tv_sec - before.tv_sec) * 1_000_000_000 + (after.tv_nsec - before.tv_nsec);
        let events = FRAMES * 3;
        eprintln!(
            "typing cost: {events} events in {FRAMES} frames: {wakeups} reads, {} ns CPU per frame (writer included)",
            nanos / i64::try_from(FRAMES).unwrap_or(1)
        );
        assert_eq!(told, [CAPS], "the keys changed nothing; the LED did");
        assert!(
            wakeups <= FRAMES + 2,
            "at most a read per frame, {wakeups} for {FRAMES}"
        );
    }
}
