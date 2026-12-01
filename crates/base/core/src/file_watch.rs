//! File and directory changes, as events on the services runtime: the one inotify driver of the
//! workspace.
//!
//! A [`FileWatch`] owns one inotify descriptor, which the runtime's IO driver polls: it starts no
//! thread and no timer, so while nothing changes it wakes nobody. Every watch is on a directory,
//! whatever is watched: events are matched by name, so what's seen doesn't depend on how a file
//! changes (a write, an editor's save through a temporary file and a rename, a symlink replaced).
//! Three shapes cover the users:
//!
//! - **a path appearing**: [`add_name`](FileWatch::add_name) the path, check whether it is there,
//!   then wait on [`changed`](FileWatch::changed) and check again;
//! - **a file or directory changing**: the same, and `changed` reports a burst of events once;
//! - **a directory's entries**: [`add_entries`](FileWatch::add_entries), then
//!   [`poll_event`](FileWatch::poll_event) or [`event`](FileWatch::event) for each entry added,
//!   removed or changed.
//!
//! The module owns the descriptor, the watch bookkeeping and reading events. What a change means,
//! and any debounce, is the caller's. The parent directory of a watched path has to exist: the
//! caller decides what its absence means ([`FileWatchError::Missing`]).

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::future::poll_fn;
use std::io;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, ready};

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use rustix::io::Errno;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::net::UnixStream;

use crate::actor::PollNext;
use crate::{Recover, Recovery};

/// Holds at least one event: 16 bytes plus a name of up to 256.
const BUFFER: usize = 4096;

/// What a watch reports besides the names of entries that appear and disappear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Entries created, deleted and renamed, both ends of a rename.
    Names,
    /// [`Names`](Self::Names), and writes to an entry.
    Contents,
    /// [`Names`](Self::Names), and changes of an entry's permissions and owner: udev grants
    /// access to a device node after it exists.
    Attributes,
}

impl Detail {
    fn mask(self) -> WatchMask {
        let names = WatchMask::CREATE
            | WatchMask::DELETE
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::ONLYDIR
            | WatchMask::MASK_ADD;
        match self {
            Self::Names => names,
            Self::Contents => names | WatchMask::MODIFY | WatchMask::CLOSE_WRITE,
            Self::Attributes => names | WatchMask::ATTRIB,
        }
    }
}

/// Which watch an event belongs to: what [`FileWatch::add_entries`] and
/// [`add_name`](FileWatch::add_name) return. Two watches on one directory have the same id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WatchId(WatchDescriptor);

/// What happened to an entry of a watched directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryChange {
    /// Created, or renamed into the directory.
    Added,
    /// Deleted, or renamed out of the directory.
    Removed,
    /// Written, or its attributes changed, as far as the watch's [`Detail`] reports those.
    Changed,
}

/// What a [`FileWatch`] saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileEvent {
    /// An entry of a watched directory changed.
    Entry {
        /// The watch that saw it.
        watch: WatchId,
        /// The entry's name in the directory.
        name: OsString,
        /// What happened to it.
        change: EntryChange,
        /// Whether the entry is a directory.
        is_dir: bool,
    },
    /// The kernel's event queue overflowed: anything may have changed. Look at the state again.
    Lost,
    /// A watched directory was removed or unmounted. The watch is gone; the others go on.
    Ended {
        /// The watch that ended.
        watch: WatchId,
        /// The directory, as it was watched.
        path: PathBuf,
    },
}

/// Why watching failed.
#[derive(Debug, thiserror::Error)]
pub enum FileWatchError {
    /// inotify can't be set up.
    #[error("setting up inotify")]
    Init(#[source] io::Error),
    /// The user has as many inotify instances as `fs.inotify.max_user_instances` allows.
    #[error("the limit of inotify instances is reached (fs.inotify.max_user_instances)")]
    InstanceLimit(#[source] io::Error),
    /// The directory to watch isn't there. Nothing is watched; a caller that waits for it
    /// watches its parent for the name (`add_name`), as long as that exists.
    #[error("{path} isn't there to watch")]
    Missing {
        /// The directory that isn't there.
        path: PathBuf,
    },
    /// The user watches as many directories as `fs.inotify.max_user_watches` allows.
    #[error(
        "the limit of inotify watches is reached watching {path} (fs.inotify.max_user_watches)"
    )]
    WatchLimit {
        /// The directory that couldn't be watched.
        path: PathBuf,
        /// What the kernel said.
        #[source]
        source: io::Error,
    },
    /// A directory can't be watched for another reason, such as a refused access.
    #[error("watching {path}")]
    Add {
        /// The directory that couldn't be watched.
        path: PathBuf,
        /// What the kernel said.
        #[source]
        source: io::Error,
    },
    /// Reading events failed.
    #[error("reading inotify events")]
    Read(#[source] io::Error),
    /// Reported by [`FileWatch::changed`]: a watched directory was removed. The watch is gone.
    #[error("the watched directory {path} was removed")]
    Ended {
        /// The directory, as it was watched.
        path: PathBuf,
    },
}

impl Recover for FileWatchError {
    /// [`Recovery::Unavailable`] for a directory that isn't there, [`Recovery::Retry`] for the
    /// rest: a limit frees up when another watcher ends.
    fn recovery(&self) -> Recovery {
        match self {
            Self::Missing { .. } => Recovery::Unavailable,
            Self::Init(_)
            | Self::InstanceLimit(_)
            | Self::WatchLimit { .. }
            | Self::Add { .. }
            | Self::Read(_)
            | Self::Ended { .. } => Recovery::Retry,
        }
    }
}

/// What a directory's watch lets through.
#[derive(Debug)]
struct Directory {
    path: PathBuf,
    /// Every entry's events, or only those of these names.
    filter: Filter,
}

#[derive(Debug)]
enum Filter {
    All,
    Names(Vec<OsString>),
}

impl Filter {
    fn lets_through(&self, name: &OsString) -> bool {
        match self {
            Self::All => true,
            Self::Names(names) => names.contains(name),
        }
    }
}

/// Watches directories with one inotify descriptor, and reports what changes in them.
///
/// Lives on the services runtime: it starts no thread, and its descriptor is polled by the
/// runtime's IO driver. Every method that waits is cancel-safe: events are read into the watch
/// itself, so a dropped future loses none. Not for the UI thread.
///
/// A watch placed after something changed doesn't see that change: place the watches first, then
/// look at the state, then wait.
#[derive(Debug)]
pub struct FileWatch {
    fd: AsyncFd<Inotify>,
    directories: HashMap<WatchDescriptor, Directory>,
    queue: VecDeque<FileEvent>,
    buffer: Vec<u8>,
}

impl FileWatch {
    /// An inotify descriptor with no watches.
    ///
    /// # Errors
    ///
    /// [`FileWatchError::InstanceLimit`] when the user's inotify instances are used up,
    /// [`FileWatchError::Init`] for any other reason inotify can't be set up.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime, or in one without IO enabled (`enable_io`, or `enable_all`).
    pub fn new() -> Result<Self, FileWatchError> {
        let inotify = Inotify::init().map_err(|source| match Errno::from_io_error(&source) {
            Some(Errno::MFILE) => FileWatchError::InstanceLimit(source),
            _ => FileWatchError::Init(source),
        })?;
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: Inotify's descriptor stays open and the same until Inotify is dropped"
        )]
        let fd =
            AsyncFd::with_interest(inotify, Interest::READABLE).map_err(FileWatchError::Init)?;
        Ok(Self {
            fd,
            directories: HashMap::new(),
            queue: VecDeque::new(),
            buffer: vec![0; BUFFER],
        })
    }

    /// Watches the entries of the directory `path`: those added, removed and, as far as `detail`
    /// says, changed, as [`FileEvent::Entry`].
    ///
    /// # Errors
    ///
    /// [`FileWatchError::Missing`] when `path` isn't there, [`FileWatchError::WatchLimit`] when
    /// the user's watches are used up, [`FileWatchError::Add`] otherwise (`path` isn't a
    /// directory, or isn't readable).
    pub fn add_entries(&mut self, path: &Path, detail: Detail) -> Result<WatchId, FileWatchError> {
        self.add(path, detail, None)
    }

    /// Watches the name of `path` in its parent directory, which has to exist: `path` itself
    /// needn't.
    ///
    /// A file, a directory or a socket that appears, disappears, is replaced or (with
    /// [`Detail::Contents`]) is written is an [`FileEvent::Entry`] with its name, and the only kind
    /// of event this watch reports on that directory. Calls for several names of one directory
    /// add up.
    ///
    /// # Errors
    ///
    /// As [`add_entries`](Self::add_entries), for the parent; [`FileWatchError::Add`] when `path`
    /// has no file name (`/`).
    pub fn add_name(&mut self, path: &Path, detail: Detail) -> Result<WatchId, FileWatchError> {
        let (Some(name), parent) = (path.file_name(), path.parent()) else {
            return Err(FileWatchError::Add {
                path: path.to_owned(),
                source: io::Error::new(io::ErrorKind::InvalidInput, "no file name"),
            });
        };
        // a relative path with one component has the working directory as its parent
        let parent = parent.filter(|parent| !parent.as_os_str().is_empty());
        self.add(
            parent.unwrap_or(Path::new(".")),
            detail,
            Some(name.to_owned()),
        )
    }

    fn add(
        &mut self,
        path: &Path,
        detail: Detail,
        only: Option<OsString>,
    ) -> Result<WatchId, FileWatchError> {
        let descriptor = self
            .fd
            .get_ref()
            .watches()
            .add(path, detail.mask())
            .map_err(|source| match Errno::from_io_error(&source) {
                Some(Errno::NOENT) => FileWatchError::Missing {
                    path: path.to_owned(),
                },
                Some(Errno::NOSPC) => FileWatchError::WatchLimit {
                    path: path.to_owned(),
                    source,
                },
                _ => FileWatchError::Add {
                    path: path.to_owned(),
                    source,
                },
            })?;
        let directory = self
            .directories
            .entry(descriptor.clone())
            .or_insert_with(|| Directory {
                path: path.to_owned(),
                filter: match only {
                    Some(_) => Filter::Names(Vec::new()),
                    None => Filter::All,
                },
            });
        match (only, &mut directory.filter) {
            (None, filter) => *filter = Filter::All,
            (Some(name), Filter::Names(names)) if !names.contains(&name) => names.push(name),
            (Some(_), _) => {}
        }
        Ok(WatchId(descriptor))
    }

    /// Stops watching. A watch that's gone already, because its directory was removed, is
    /// ignored.
    pub fn remove(&mut self, watch: &WatchId) {
        if self.directories.remove(&watch.0).is_some()
            && let Err(error) = self.fd.get_ref().watches().remove(watch.0.clone())
        {
            // the kernel drops the watch of a directory removed in between by itself
            tracing::debug!(%error, "removing a watch that is gone");
        }
    }

    /// Polls for the next event. Pending until one comes; the waker is woken by the runtime's IO
    /// driver, never by a timer.
    ///
    /// # Errors
    ///
    /// [`FileWatchError::Read`] when reading from inotify fails.
    pub fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Result<FileEvent, FileWatchError>> {
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Poll::Ready(Ok(event));
            }
            let mut ready =
                ready!(self.fd.poll_read_ready_mut(cx)).map_err(FileWatchError::Read)?;
            let Self {
                directories,
                queue,
                buffer,
                ..
            } = self;
            let buffer = buffer.as_mut_slice();
            let read = ready.try_io(|fd| {
                for event in fd.get_mut().read_events(buffer)? {
                    if let Some(event) = translate(directories, &event) {
                        queue.push_back(event);
                    }
                }
                Ok(())
            });
            match read {
                Ok(read) => read.map_err(FileWatchError::Read)?,
                // spurious readiness, which try_io has cleared: poll again to register the waker
                Err(_would_block) => {}
            }
        }
    }

    /// The next event. Cancel-safe.
    ///
    /// # Errors
    ///
    /// As [`poll_event`](Self::poll_event).
    pub async fn event(&mut self) -> Result<FileEvent, FileWatchError> {
        poll_fn(|cx| self.poll_event(cx)).await
    }

    /// Resolves once when something happened to what's watched, for a burst of events: those
    /// that arrived with it are dropped. Cancel-safe.
    ///
    /// # Errors
    ///
    /// As [`poll_event`](Self::poll_event), and [`FileWatchError::Ended`] when a watched
    /// directory was removed.
    pub async fn changed(&mut self) -> Result<(), FileWatchError> {
        match self.event().await? {
            FileEvent::Ended { path, .. } => Err(FileWatchError::Ended { path }),
            FileEvent::Entry { .. } | FileEvent::Lost => {
                self.queue
                    .retain(|event| matches!(event, FileEvent::Ended { .. }));
                Ok(())
            }
        }
    }
}

/// Resolves once a socket exists at `path`: at once, or when it's created.
///
/// Only a missing socket is waited for: one that exists but takes no connections yet resolves
/// too, and the caller's next connect fails with whatever recovery that error has.
///
/// # Errors
///
/// As [`FileWatch::add_name`] and [`FileWatch::changed`].
pub async fn wait_for_socket(path: &Path) -> Result<(), FileWatchError> {
    let mut watch = FileWatch::new()?;
    watch.add_name(path, Detail::Names)?;
    // checked after the watch is placed, so a socket created in between isn't missed
    match UnixStream::connect(path).await {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Ok(()),
    }
    watch.changed().await
}

/// What `event` is to the caller, or `None` when it is of no interest: a name nobody watches, or
/// a watch that was removed.
fn translate(
    directories: &mut HashMap<WatchDescriptor, Directory>,
    event: &inotify::Event<&std::ffi::OsStr>,
) -> Option<FileEvent> {
    if event.mask.contains(EventMask::Q_OVERFLOW) {
        return Some(FileEvent::Lost);
    }
    if event.mask.contains(EventMask::IGNORED) {
        let directory = directories.remove(&event.wd)?;
        return Some(FileEvent::Ended {
            watch: WatchId(event.wd.clone()),
            path: directory.path,
        });
    }
    let directory = directories.get(&event.wd)?;
    let name = event.name?.to_owned();
    if !directory.filter.lets_through(&name) {
        return None;
    }
    let change = if event
        .mask
        .intersects(EventMask::CREATE | EventMask::MOVED_TO)
    {
        EntryChange::Added
    } else if event
        .mask
        .intersects(EventMask::DELETE | EventMask::MOVED_FROM)
    {
        EntryChange::Removed
    } else {
        EntryChange::Changed
    };
    Some(FileEvent::Entry {
        watch: WatchId(event.wd.clone()),
        name,
        change,
        is_dir: event.mask.contains(EventMask::ISDIR),
    })
}

impl PollNext for FileWatch {
    type Item = Result<FileEvent, FileWatchError>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_event(cx).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fs;
    use std::time::Duration;

    use tempfile::TempDir;
    use tokio::time::timeout;
    use tokio_util::sync::CancellationToken;

    use super::*;

    const A_WHILE: Duration = Duration::from_secs(5);
    const QUIET: Duration = Duration::from_millis(150);

    async fn quiet(watch: &mut FileWatch) {
        assert!(timeout(QUIET, watch.changed()).await.is_err());
    }

    #[tokio::test]
    async fn waiting_for_a_socket_ends_at_once_when_it_takes_connections() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a.sock");
        let _listener = tokio::net::UnixListener::bind(&path).unwrap();
        timeout(A_WHILE, wait_for_socket(&path))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn waiting_for_a_socket_ends_at_once_on_one_left_behind() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        timeout(A_WHILE, wait_for_socket(&path))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn waiting_for_a_socket_in_a_missing_directory_fails() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("gone").join("a.sock");
        assert!(wait_for_socket(&path).await.is_err());
    }

    #[tokio::test]
    async fn waiting_for_a_socket_goes_on_while_other_files_are_created() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a.sock");
        let mut waiting = Box::pin(wait_for_socket(&path));
        assert!(timeout(QUIET, &mut waiting).await.is_err());
        fs::write(dir.path().join("unrelated"), "").unwrap();
        assert!(timeout(QUIET, &mut waiting).await.is_err());

        let _listener = tokio::net::UnixListener::bind(&path).unwrap();
        timeout(A_WHILE, waiting).await.unwrap().unwrap();
    }

    async fn entry(watch: &mut FileWatch) -> (OsString, EntryChange) {
        match timeout(A_WHILE, watch.event()).await.unwrap().unwrap() {
            FileEvent::Entry { name, change, .. } => (name, change),
            other => panic!("not an entry: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_path_that_appears_is_seen_and_one_that_doesnt_exist_yet_waits() {
        let root = TempDir::new().unwrap();
        let socket = root.path().join("socket");
        let mut watch = FileWatch::new().unwrap();
        watch.add_name(&socket, Detail::Names).unwrap();
        assert!(!socket.exists());
        quiet(&mut watch).await;
        fs::write(root.path().join("other"), "").unwrap();
        quiet(&mut watch).await;
        fs::write(&socket, "").unwrap();
        timeout(A_WHILE, watch.changed()).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_burst_of_writes_is_one_change() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("file");
        let mut watch = FileWatch::new().unwrap();
        watch.add_name(&file, Detail::Contents).unwrap();
        for text in ["a", "b", "c"] {
            fs::write(&file, text).unwrap();
        }
        timeout(A_WHILE, watch.changed()).await.unwrap().unwrap();
        quiet(&mut watch).await;
        fs::write(&file, "d").unwrap();
        timeout(A_WHILE, watch.changed()).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn writes_are_seen_only_when_the_detail_says_so() {
        let root = TempDir::new().unwrap();
        let file = root.path().join("file");
        fs::write(&file, "").unwrap();
        let mut watch = FileWatch::new().unwrap();
        watch.add_name(&file, Detail::Names).unwrap();
        fs::write(&file, "changed").unwrap();
        quiet(&mut watch).await;
        fs::rename(&file, root.path().join("moved")).unwrap();
        timeout(A_WHILE, watch.changed()).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn entries_added_and_removed_come_with_their_names() {
        let root = TempDir::new().unwrap();
        let mut watch = FileWatch::new().unwrap();
        watch.add_entries(root.path(), Detail::Names).unwrap();
        let node = root.path().join("event3");
        fs::write(&node, "").unwrap();
        assert_eq!(
            entry(&mut watch).await,
            ("event3".into(), EntryChange::Added)
        );
        fs::remove_file(&node).unwrap();
        assert_eq!(
            entry(&mut watch).await,
            ("event3".into(), EntryChange::Removed)
        );
    }

    #[tokio::test]
    async fn attributes_are_reported_for_a_detail_that_asks() {
        let root = TempDir::new().unwrap();
        let node = root.path().join("event3");
        fs::write(&node, "").unwrap();
        let mut watch = FileWatch::new().unwrap();
        watch.add_entries(root.path(), Detail::Attributes).unwrap();
        let permissions = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        fs::set_permissions(&node, permissions).unwrap();
        assert_eq!(
            entry(&mut watch).await,
            ("event3".into(), EntryChange::Changed)
        );
    }

    #[tokio::test]
    async fn names_of_one_directory_add_up_and_others_stay_quiet() {
        let root = TempDir::new().unwrap();
        let mut watch = FileWatch::new().unwrap();
        let first = watch
            .add_name(&root.path().join("a"), Detail::Names)
            .unwrap();
        let second = watch
            .add_name(&root.path().join("b"), Detail::Names)
            .unwrap();
        assert_eq!(first, second);
        fs::write(root.path().join("c"), "").unwrap();
        quiet(&mut watch).await;
        fs::write(root.path().join("b"), "").unwrap();
        assert_eq!(entry(&mut watch).await, ("b".into(), EntryChange::Added));
        watch.add_entries(root.path(), Detail::Names).unwrap();
        fs::write(root.path().join("d"), "").unwrap();
        assert_eq!(entry(&mut watch).await, ("d".into(), EntryChange::Added));
    }

    #[tokio::test]
    async fn a_removed_watch_reports_nothing() {
        let root = TempDir::new().unwrap();
        let mut watch = FileWatch::new().unwrap();
        let id = watch.add_entries(root.path(), Detail::Names).unwrap();
        watch.remove(&id);
        fs::write(root.path().join("a"), "").unwrap();
        quiet(&mut watch).await;
    }

    #[tokio::test]
    async fn a_missing_parent_is_an_error_that_says_unavailable() {
        let root = TempDir::new().unwrap();
        let mut watch = FileWatch::new().unwrap();
        let missing = root.path().join("missing");
        for error in [
            watch
                .add_name(&missing.join("socket"), Detail::Names)
                .unwrap_err(),
            watch.add_entries(&missing, Detail::Names).unwrap_err(),
        ] {
            assert_matches!(&error, FileWatchError::Missing { path } if path == &missing);
            assert_eq!(error.recovery(), Recovery::Unavailable);
        }
        // the caller waits in the nearest directory that exists, as the lock and polkit do
        watch.add_name(&missing, Detail::Names).unwrap();
        fs::create_dir(&missing).unwrap();
        timeout(A_WHILE, watch.changed()).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_removed_directory_ends_its_watch() {
        let root = TempDir::new().unwrap();
        let directory = root.path().join("watched");
        fs::create_dir(&directory).unwrap();
        let mut watch = FileWatch::new().unwrap();
        let id = watch.add_entries(&directory, Detail::Names).unwrap();
        fs::remove_dir(&directory).unwrap();
        let event = timeout(A_WHILE, watch.event()).await.unwrap().unwrap();
        assert_eq!(
            event,
            FileEvent::Ended {
                watch: id,
                path: directory.clone()
            }
        );

        fs::create_dir(&directory).unwrap();
        watch.add_entries(&directory, Detail::Names).unwrap();
        fs::remove_dir(&directory).unwrap();
        let error = timeout(A_WHILE, watch.changed())
            .await
            .unwrap()
            .unwrap_err();
        assert_matches!(error, FileWatchError::Ended { path } if path == directory);
    }

    #[tokio::test]
    async fn a_wait_dropped_before_an_event_loses_none_and_events_read_together_come_one_by_one() {
        let root = TempDir::new().unwrap();
        let mut watch = FileWatch::new().unwrap();
        watch.add_entries(root.path(), Detail::Names).unwrap();
        assert!(timeout(QUIET, watch.event()).await.is_err());
        fs::write(root.path().join("a"), "").unwrap();
        fs::write(root.path().join("b"), "").unwrap();
        assert_eq!(entry(&mut watch).await.0, "a");
        assert_eq!(entry(&mut watch).await.0, "b");
    }

    #[tokio::test]
    async fn a_loop_selecting_on_a_token_stops_with_it() {
        let root = TempDir::new().unwrap();
        let mut watch = FileWatch::new().unwrap();
        watch.add_entries(root.path(), Detail::Names).unwrap();
        let token = CancellationToken::new();
        let stop = token.clone();
        let seen = tokio::spawn(async move {
            let mut seen = 0;
            loop {
                tokio::select! {
                    () = stop.cancelled() => return seen,
                    changed = watch.changed() => {
                        changed.unwrap();
                        seen += 1;
                    }
                }
            }
        });
        fs::write(root.path().join("a"), "").unwrap();
        tokio::time::sleep(QUIET).await;
        token.cancel();
        assert_eq!(timeout(A_WHILE, seen).await.unwrap().unwrap(), 1);
    }
}
