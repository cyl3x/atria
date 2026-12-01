//! The [`Watcher`]: tells the runtime when the config or the settings changed, for hot
//! reload. It decides which directories core's `FileWatch` follows and what a change in them means;
//! reloading what changed is the caller's.
//!
//! Every watch is on a directory, and events are matched by name, so what's seen doesn't depend on
//! how a file changes: a write, an editor's save through a temporary file and a rename, a symlink
//! replaced by home-manager, or a file appearing that wasn't there. A watched path whose parent is
//! missing is followed from its nearest existing ancestor. After each batch the watches are placed
//! again from the paths, which follows a config directory replaced as a whole.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atria_core::{Detail, FileEvent, FileWatch, FileWatchError, WatchId, spawn_blocking_as};
use tokio::runtime::Handle;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::Error;

/// How long after the last event a batch is reported.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// What the watcher follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchPaths {
    /// The config directory. Its `.slint` files count, in subdirectories too; hidden files and
    /// directories (`.git`, emacs' lock file `.#shell.slint`) don't.
    pub config: PathBuf,
    /// `settings.toml`.
    pub settings: PathBuf,
}

/// What changed in one batch. A batch has at least one change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// A `.slint` file or a directory in the config directory, the directory itself, or a
    /// directory above it.
    pub config: bool,
    /// `settings.toml`, or a directory on its path.
    pub settings: bool,
}

impl Changes {
    const ALL: Self = Self {
        config: true,
        settings: true,
    };

    fn any(self) -> bool {
        self != Self::default()
    }

    fn add(&mut self, other: Self) {
        self.config |= other.config;
        self.settings |= other.settings;
    }
}

/// Watches the config directory and the settings with a [`FileWatch`], and reports changes in
/// debounced batches.
///
/// Lives on the services runtime: it starts no thread, and the watch's inotify descriptor is
/// polled by the runtime's IO driver, so the runtime needs IO enabled (`enable_io`, or
/// `enable_all`); without it tokio panics. Placing the watches walks the config directory in
/// [`atria_core::spawn_blocking`].
///
/// Not seen: edits inside a symlinked subdirectory of the config directory (subdirectories are
/// followed only when they're real directories), edits to the target of a symlinked
/// `settings.toml` while the link itself stays (replacing the link is seen), and a directory
/// replaced above the parent of a watched path, unless that's the config directory or a path that
/// didn't exist.
#[derive(Debug)]
pub struct Watcher {
    watch: FileWatch,
    paths: WatchPaths,
    dirs: WatchedDirs,
}

/// What each watch descriptor watches.
type WatchedDirs = HashMap<WatchId, WatchedDir>;

/// One watched directory.
#[derive(Debug, Default)]
struct WatchedDir {
    /// The paths that led to it: one directory can be reached as the config directory and as the
    /// parent of `settings.toml`, through different symlinks.
    paths: Vec<PathBuf>,
    /// Whether it's the config directory or one of its subdirectories.
    in_config: bool,
}

impl Watcher {
    /// Sets up inotify and places the watches, so a change made after this resolves is reported.
    ///
    /// Must run on the services runtime with IO enabled (see [`Watcher`]). A path that doesn't
    /// exist isn't an error: it's reported once it appears. Relative paths are resolved against
    /// the working directory now.
    ///
    /// # Errors
    ///
    /// When inotify can't be set up ([`Error::Inotify`]), a relative path can't be resolved
    /// ([`Error::Resolve`]), or the task placing the watches fails ([`Error::Watch`]). A single
    /// watch that can't be placed only logs a warning: that path's changes are missed.
    pub async fn new(paths: WatchPaths) -> Result<Self, Error> {
        let paths = WatchPaths {
            config: absolute(paths.config)?,
            settings: absolute(paths.settings)?,
        };
        let watch = FileWatch::new().map_err(|source| Error::Inotify { source })?;
        let (watch, dirs) = place_watches(watch, &paths, WatchedDirs::new()).await?;
        Ok(Self { watch, paths, dirs })
    }

    /// Reports changes until `token` is cancelled, then returns `Ok`.
    ///
    /// `on_change` gets each batch about 100 ms after its last event, on the services runtime;
    /// forwarding it to the UI thread is the caller's. By then the watches follow the new state of
    /// the paths, so reloading after `on_change` misses nothing.
    ///
    /// # Errors
    ///
    /// When reading inotify events fails ([`Error::Read`]) or placing the watches fails
    /// ([`Error::Watch`]). Either ends the watching.
    pub async fn run(
        self,
        token: CancellationToken,
        mut on_change: impl FnMut(Changes),
    ) -> Result<(), Error> {
        let Self {
            mut watch,
            paths,
            mut dirs,
        } = self;
        let mut pending = Changes::default();
        let mut deadline = None;
        loop {
            tokio::select! {
                () = token.cancelled() => return Ok(()),
                event = watch.event() => {
                    let changes = classify(&paths, &dirs, &event.map_err(|source| Error::Read { source })?);
                    if changes.any() {
                        pending.add(changes);
                        deadline = Some(Instant::now() + DEBOUNCE);
                    }
                }
                () = wait_until(deadline) => {
                    deadline = None;
                    let placed = place_watches(watch, &paths, std::mem::take(&mut dirs));
                    let Some(placed) = token.run_until_cancelled(placed).await else {
                        return Ok(());
                    };
                    (watch, dirs) = placed?;
                    on_change(std::mem::take(&mut pending));
                }
            }
        }
    }
}

fn absolute(path: PathBuf) -> Result<PathBuf, Error> {
    std::path::absolute(&path).map_err(|source| Error::Resolve { path, source })
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// What `event` changed, if anything.
fn classify(paths: &WatchPaths, dirs: &WatchedDirs, event: &FileEvent) -> Changes {
    let (watch, name, is_dir) = match event {
        FileEvent::Lost => return Changes::ALL,
        // the parent's watch reports the directory's removal, and the next batch places the
        // watches again
        FileEvent::Ended { .. } => return Changes::default(),
        FileEvent::Entry {
            watch,
            name,
            is_dir,
            ..
        } => (watch, name, *is_dir),
    };
    let Some(dir) = dirs.get(watch) else {
        return Changes::default();
    };
    let mut changes = Changes::default();
    // a path changed when its entry or one of its directories did
    for parent in &dir.paths {
        let entry = parent.join(name);
        changes.config |= paths.config.starts_with(&entry);
        changes.settings |= paths.settings.starts_with(&entry);
    }
    let slint = Path::new(name).extension() == Some(OsStr::new("slint"));
    // a directory can hold .slint files
    changes.config |= dir.in_config && !is_hidden(name) && (slint || is_dir);
    changes
}

fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

/// Places the watches `paths` need now, keeping those already placed and removing those no longer
/// needed. The watch goes through the blocking task and comes back with the directories.
async fn place_watches(
    watch: FileWatch,
    paths: &WatchPaths,
    old: WatchedDirs,
) -> Result<(FileWatch, WatchedDirs), Error> {
    let paths = paths.clone();
    spawn_blocking_as(&Handle::current(), "config-watch", move || {
        place_watches_blocking(watch, &paths, old)
    })
    .await
    .map_err(|source| Error::Watch { source })
}

fn place_watches_blocking(
    mut watch: FileWatch,
    paths: &WatchPaths,
    old: WatchedDirs,
) -> (FileWatch, WatchedDirs) {
    let mut dirs = WatchedDirs::new();
    for path in [&paths.config, &paths.settings] {
        // the nearest existing ancestor, so that a path that doesn't exist yet is seen appearing
        for ancestor in path.ancestors().skip(1) {
            if place(&mut watch, &mut dirs, ancestor).is_some() {
                break;
            }
        }
    }

    let mut config_dirs = vec![paths.config.clone()];
    while let Some(path) = config_dirs.pop() {
        let Some(dir) = place(&mut watch, &mut dirs, &path) else {
            continue;
        };
        // reached before, through a bind mount
        if std::mem::replace(&mut dir.in_config, true) {
            continue;
        }
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) => {
                warn!(
                    path = %path.display(),
                    error = &error as &dyn std::error::Error,
                    "can't list a config directory, changes in its subdirectories are missed",
                );
                continue;
            }
        };
        // an entry that can't be read is skipped like one that's gone
        for entry in entries.flatten() {
            // file_type doesn't follow symlinks, so a link out of the tree isn't watched
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && !is_hidden(&entry.file_name()) {
                config_dirs.push(entry.path());
            }
        }
    }

    for id in old.into_keys() {
        if !dirs.contains_key(&id) {
            watch.remove(&id);
        }
    }
    (watch, dirs)
}

/// Watches the directory at `path`, or returns `None` when it isn't there or can't be watched.
fn place<'a>(
    watch: &mut FileWatch,
    dirs: &'a mut WatchedDirs,
    path: &Path,
) -> Option<&'a mut WatchedDir> {
    match watch.add_entries(path, Detail::Contents) {
        Ok(id) => {
            let dir = dirs.entry(id).or_default();
            if !dir.paths.iter().any(|known| known == path) {
                dir.paths.push(path.to_owned());
            }
            Some(dir)
        }
        // a path that isn't there yet, or isn't a directory, is followed from its ancestor
        Err(FileWatchError::Missing { .. }) => None,
        Err(FileWatchError::Add { source, .. })
            if source.kind() == io::ErrorKind::NotADirectory =>
        {
            None
        }
        Err(error) => {
            warn!(
                path = %path.display(),
                error = &error as &dyn std::error::Error,
                "can't watch, changes there are missed",
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;
    use tokio::sync::mpsc;
    use tokio::time::{sleep, timeout};

    use super::*;

    /// Longer than the debounce plus scheduling noise on a loaded machine.
    const REPORTED_WITHIN: Duration = Duration::from_secs(2);
    /// How long nothing must arrive to count as silence.
    const QUIET: Duration = Duration::from_millis(300);

    const CONFIG: Changes = Changes {
        config: true,
        settings: false,
    };
    const SETTINGS: Changes = Changes {
        config: false,
        settings: true,
    };

    struct Running {
        changes: mpsc::UnboundedReceiver<Changes>,
        token: CancellationToken,
    }

    impl Running {
        async fn start(paths: WatchPaths) -> Self {
            let watcher = Watcher::new(paths).await.unwrap();
            let (sender, changes) = mpsc::unbounded_channel();
            let token = CancellationToken::new();
            tokio::spawn(watcher.run(token.clone(), move |batch| sender.send(batch).unwrap()));
            Self { changes, token }
        }

        async fn next(&mut self) -> Changes {
            timeout(REPORTED_WITHIN, self.changes.recv())
                .await
                .expect("no change reported")
                .unwrap()
        }

        async fn assert_quiet(&mut self) {
            if let Ok(batch) = timeout(QUIET, self.changes.recv()).await {
                panic!("unexpected change: {batch:?}");
            }
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.token.cancel();
        }
    }

    /// A config directory with `shell.slint`, and a path for the settings next to it.
    fn layout(root: &Path) -> WatchPaths {
        let config = root.join("config");
        fs::create_dir(&config).unwrap();
        fs::write(config.join("shell.slint"), "export component Shell {}").unwrap();
        WatchPaths {
            config,
            settings: root.join("settings.toml"),
        }
    }

    #[tokio::test]
    async fn a_write_is_reported() {
        let root = TempDir::new().unwrap();
        let paths = layout(root.path());
        fs::write(&paths.settings, "accent = \"#000000\"").unwrap();
        let mut running = Running::start(paths.clone()).await;

        fs::write(&paths.settings, "accent = \"#ffffff\"").unwrap();
        assert_eq!(running.next().await, SETTINGS);

        fs::write(
            paths.config.join("shell.slint"),
            "export component Shell { }",
        )
        .unwrap();
        assert_eq!(running.next().await, CONFIG);
        running.assert_quiet().await;
    }

    #[tokio::test]
    async fn unrelated_files_are_ignored() {
        let root = TempDir::new().unwrap();
        let paths = layout(root.path());
        let mut running = Running::start(paths.clone()).await;

        fs::write(root.path().join("notes.md"), "").unwrap();
        fs::write(paths.config.join("README.md"), "").unwrap();
        fs::write(paths.config.join(".#shell.slint"), "").unwrap();
        fs::create_dir(paths.config.join(".git")).unwrap();
        fs::write(paths.config.join(".git").join("x.slint"), "").unwrap();
        running.assert_quiet().await;
    }

    #[tokio::test]
    async fn a_save_through_a_temporary_file_is_reported() {
        let root = TempDir::new().unwrap();
        let paths = layout(root.path());
        let mut running = Running::start(paths.clone()).await;

        let temporary = paths.config.join(".shell.slint.tmp");
        fs::write(&temporary, "export component Shell { }").unwrap();
        fs::rename(&temporary, paths.config.join("shell.slint")).unwrap();
        assert_eq!(running.next().await, CONFIG);

        let temporary = root.path().join("settings.toml.tmp");
        fs::write(&temporary, "radius = 1").unwrap();
        fs::rename(&temporary, &paths.settings).unwrap();
        assert_eq!(running.next().await, SETTINGS);
        running.assert_quiet().await;
    }

    #[tokio::test]
    async fn files_created_after_watching_started_are_reported() {
        let root = TempDir::new().unwrap();
        let mut paths = layout(root.path());
        // the settings' directory doesn't exist yet either
        paths.settings = root.path().join("later").join("settings.toml");
        let mut running = Running::start(paths.clone()).await;

        fs::create_dir(root.path().join("later")).unwrap();
        fs::write(&paths.settings, "a = 1").unwrap();
        assert_eq!(running.next().await, SETTINGS);

        // the directory that appeared is watched now
        fs::write(&paths.settings, "a = 2").unwrap();
        assert_eq!(running.next().await, SETTINGS);
        running.assert_quiet().await;
    }

    #[tokio::test]
    async fn a_new_subdirectory_of_the_config_is_watched() {
        let root = TempDir::new().unwrap();
        let paths = layout(root.path());
        let mut running = Running::start(paths.clone()).await;

        let widgets = paths.config.join("widgets");
        fs::create_dir(&widgets).unwrap();
        assert_eq!(running.next().await, CONFIG);

        fs::write(widgets.join("clock.slint"), "export component Clock {}").unwrap();
        assert_eq!(running.next().await, CONFIG);
        running.assert_quiet().await;
    }

    #[tokio::test]
    async fn a_swapped_config_symlink_is_followed() {
        // as home-manager switches generations: ~/.config/atria points to a new store path
        let root = TempDir::new().unwrap();
        for generation in ["one", "two"] {
            let dir = root.path().join(generation);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("shell.slint"), "export component Shell {}").unwrap();
            fs::write(dir.join("settings.toml"), "").unwrap();
        }
        let config = root.path().join("atria");
        symlink(root.path().join("one"), &config).unwrap();
        let paths = WatchPaths {
            settings: config.join("settings.toml"),
            config,
        };
        let mut running = Running::start(paths.clone()).await;

        let replacement = root.path().join("atria.new");
        symlink(root.path().join("two"), &replacement).unwrap();
        fs::rename(&replacement, &paths.config).unwrap();
        assert_eq!(
            running.next().await,
            Changes {
                config: true,
                settings: true
            }
        );

        fs::write(
            root.path().join("two").join("shell.slint"),
            "export component Shell { }",
        )
        .unwrap();
        assert_eq!(running.next().await, CONFIG);

        // the previous generation isn't watched anymore
        fs::write(
            root.path().join("one").join("shell.slint"),
            "export component Shell { }",
        )
        .unwrap();
        running.assert_quiet().await;
    }

    // paused time: the gaps and the debounce are virtual, so a loaded machine can't stretch a gap
    // past the debounce and split the burst; the inotify events themselves stay real
    #[tokio::test(start_paused = true)]
    async fn a_burst_is_one_batch() {
        let root = TempDir::new().unwrap();
        let paths = layout(root.path());
        let mut running = Running::start(paths.clone()).await;

        // spread over longer than the debounce, but with shorter gaps
        for round in 0..8 {
            fs::write(paths.config.join("shell.slint"), format!("// {round}")).unwrap();
            fs::write(&paths.settings, format!("# {round}")).unwrap();
            sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(
            running.next().await,
            Changes {
                config: true,
                settings: true
            }
        );
        running.assert_quiet().await;
    }

    #[tokio::test]
    async fn cancelling_ends_the_run() {
        let root = TempDir::new().unwrap();
        let watcher = Watcher::new(layout(root.path())).await.unwrap();
        let token = CancellationToken::new();
        let run = tokio::spawn(watcher.run(token.clone(), |_| {}));
        token.cancel();
        timeout(REPORTED_WITHIN, run)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
