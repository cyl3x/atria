//! The [`Applications`] service: while a counting window wants the desktop entries it reads and
//! follows them, answers the lookup of an app id's entry, and launches what a config asks for.
//!
//! **What holds the actor up:** nothing waits for a file or a peer on the actor. The directories
//! are read on the blocking pool, an entry is looked up there, and a launch (which asks the user
//! manager for a scope) and the writes of the launch counts go out on calls of their own.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::{Detail, FileEvent, FileWatch, FileWatchError, error_chain, spawn_blocking};
use tokio::task::JoinError;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::application::Application;
use crate::history::{self, History};
use crate::launch::{self, LaunchSearchView, RecordLaunch};
use crate::read::{Classes, Resolved, Scan, Signature, read_one, resolve, scan};
use crate::view::{ApplicationsView, EntryFor, Launch, Search, entry};
use crate::{Backends, Error, Starter};

/// The `source` of the applications in `LaunchSearch`'s rows.
pub(crate) const APPLICATIONS_SOURCE: &str = "applications";

/// How long the directories stay quiet before they are read again: a package installs many files.
const SETTLE: Duration = Duration::from_millis(250);
/// How often a read looks again for directories below the applications directories it didn't
/// watch yet.
const PASSES: u8 = 3;

/// What the service publishes: the applications, by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ApplicationsState {
    /// The installed applications as last read, ordered by name without regard to case. Empty
    /// until something wants them; kept as it was when nothing does.
    pub applications: Vec<Application>,
    /// Grows each time the launch counts change, those of the applications and those of a config's
    /// own items, and each time the applications are read.
    pub revision: u32,
    /// The starts of a config's own items.
    pub(crate) items: History,
}

/// Where the service reads and how it starts programs.
#[derive(Debug, Clone)]
pub struct ApplicationsConfig {
    backends: Backends,
    starter: Starter,
}

impl ApplicationsConfig {
    /// A config that reads `backends` and starts applications with `starter`.
    #[must_use]
    pub fn new(backends: Backends, starter: Starter) -> Self {
        Self { backends, starter }
    }

    /// The machine's own: its applications and state directories, and scopes of the user's
    /// systemd manager.
    #[must_use]
    pub fn system() -> Self {
        Self::new(Backends::system(), Starter::user())
    }
}

/// The files the service writes, one call at a time each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    /// The launch counts of the applications.
    Counts,
    /// The starts of a config's own items.
    Items,
}

/// What watches the directories while the applications are wanted.
#[derive(Debug)]
struct Watching {
    watch: FileWatch,
    watched: BTreeSet<PathBuf>,
}

/// The applications service. While a counting window reads the list, it reads every applications
/// directory on the blocking pool, follows them with one inotify descriptor, and reads again once
/// after a burst of changes; otherwise only what a lookup or a launch needs is read. A run fails,
/// as [`Recovery::Retry`](atria_core::Recovery::Retry), when inotify can't be set up or read, or
/// a job on the blocking pool doesn't finish.
#[derive(Debug)]
pub struct Applications {
    backends: Arc<Backends>,
    starter: Starter,
    /// The launches of the applications, which the state's list shows.
    history: History,
    /// The starts of a config's own items.
    items: History,
    /// The applications by class, built by the first lookup that needs it and rebuilt once the
    /// directories change.
    classes: Option<Arc<Classes>>,
    /// The directories as the last lookup found them.
    signature: Option<Signature>,
    /// Present while the applications are wanted.
    watching: Option<Watching>,
    /// The directories below the applications directories, as the last read found them.
    below: Vec<PathBuf>,
    /// When the directories have been quiet long enough to read them again.
    settle_at: Option<Instant>,
    /// The read that counts: an earlier one's result is out of date.
    read_id: u32,
    /// How many times this read looked again for new directories.
    passes: u8,
}

impl Service for Applications {
    const NAME: &'static str = "applications";
    const QUEUE: usize = 32;
    type Config = ApplicationsConfig;
    type State = ApplicationsState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<ApplicationsView>()
            .action(Self::launch)
            .function::<Search, _>()
            .query::<EntryFor>();
        surface
            .global::<LaunchSearchView>()
            .action(Self::record_launch)
            .function::<launch::Search, _>()
            .function::<launch::SearchItems, _>();
    }

    async fn start(config: &ApplicationsConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let backends = Arc::new(config.backends.clone());
        let history = load(backends.state_file.clone()).await?;
        let items = load(backends.launches_file.clone()).await?;
        ctx.publish(ApplicationsState {
            applications: Vec::new(),
            revision: 0,
            items: items.clone(),
        });
        Ok(Self {
            backends,
            starter: config.starter.clone(),
            history,
            items,
            classes: None,
            signature: None,
            watching: None,
            below: Vec::new(),
            settle_at: None,
            read_id: 0,
            passes: 0,
        })
    }

    /// The directories are read and followed while a window reads the applications.
    ///
    /// A timer waits out a burst of changes. Each asked app id that isn't empty is looked up once
    /// it is asked.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        if needs.reads(ApplicationsView::APPLICATIONS) {
            work.hold("applications", Self::follow, Self::unfollow);
        }
        if self.watching.is_some() {
            work.poll("changes", Self::poll_changes, Self::changed);
            work.at("quiet-period", self.settle_at, Self::settled);
        }
        for ask in needs.queries::<EntryFor>() {
            if !ask.app_id.is_empty() {
                work.hold_for("entry", ask.clone(), Self::look_up, Self::forget);
            }
        }
        work
    }
}

impl Applications {
    fn launch(
        &mut self,
        Launch {
            application_id: id,
            action_id: action,
            token,
        }: Launch,
        ctx: &mut Ctx<Self>,
    ) {
        // the list when it is wanted, the entry alone otherwise
        let listed = self.watching.is_some();
        let known = listed
            .then(|| {
                ctx.published()
                    .applications
                    .iter()
                    .find(|item| item.id == id)
            })
            .flatten()
            .cloned();
        let job = Launching {
            backends: Arc::clone(&self.backends),
            starter: self.starter.clone(),
            id,
            action,
            token,
        };
        ctx.spawn(job.run(listed, known), Self::launched);
    }

    fn record_launch(
        &mut self,
        RecordLaunch {
            source,
            item_id: id,
        }: RecordLaunch,
        ctx: &mut Ctx<Self>,
    ) {
        if source == APPLICATIONS_SOURCE {
            debug!(id, "applications are counted by their launch");
            return;
        }
        self.items
            .record(&history::item_key(&source, &id), history::now());
        ctx.update(|state| {
            state.items = self.items.clone();
            state.revision = state.revision.wrapping_add(1);
        });
        let items = self.items.clone();
        Self::save(Lane::Items, self.backends.launches_file.clone(), items, ctx);
    }

    /// Reads the directories and follows them.
    fn follow(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.watching = Some(Watching {
            watch: FileWatch::new().map_err(Error::Watch)?,
            watched: BTreeSet::new(),
        });
        // a profile switch replaces symlinks that inotify can't see, so every wish reads anew
        self.passes = 0;
        self.read(ctx);
        Ok(())
    }

    /// Stops following; the list stays as it was last read.
    fn unfollow(&mut self, _ctx: &mut Ctx<Self>) {
        self.watching = None;
        self.settle_at = None;
        // a read still out was for the wish that ended
        self.read_id = self.read_id.wrapping_add(1);
    }

    /// Reads every directory. The watches come first, so a change while reading is seen.
    fn read(&mut self, ctx: &mut Ctx<Self>) {
        if let Some(watching) = &mut self.watching {
            for directory in self.backends.applications.iter().chain(&self.below) {
                watching.add(directory);
            }
        }
        self.read_id = self.read_id.wrapping_add(1);
        let (id, backends) = (self.read_id, Arc::clone(&self.backends));
        ctx.spawn_blocking(move || (id, scan(&backends)), Self::read_done);
    }

    fn read_done(&mut self, (id, mut scan): (u32, Scan), ctx: &mut Ctx<Self>) {
        if id != self.read_id {
            return;
        }
        self.history.apply(&mut scan.applications);
        debug!(
            applications = scan.applications.len(),
            "read the applications"
        );
        ctx.update(|state| {
            state.applications = scan.applications;
            state.revision = state.revision.wrapping_add(1);
        });
        self.below = scan.directories;
        // a directory the read found below the ones watched is watched and read again
        let unwatched = self.watching.as_ref().is_some_and(|watching| {
            self.below
                .iter()
                .any(|directory| !watching.watched.contains(directory))
        });
        if unwatched && self.passes < PASSES {
            self.passes += 1;
            self.read(ctx);
        }
    }

    fn poll_changes(&mut self, cx: &mut Context<'_>) -> Poll<Result<FileEvent, FileWatchError>> {
        match &mut self.watching {
            Some(watching) => watching.watch.poll_event(cx),
            None => Poll::Pending,
        }
    }

    fn changed(
        &mut self,
        event: Result<FileEvent, FileWatchError>,
        _ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        if let FileEvent::Ended { path, .. } = event.map_err(Error::Watch)? {
            debug!(path = %path.display(), "an applications directory went away");
            // its watch is gone: the next read follows the directory anew
            if let Some(watching) = &mut self.watching {
                watching.watched.remove(&path);
            }
        }
        self.settle_at = Some(Instant::now() + SETTLE);
        Ok(())
    }

    fn settled(&mut self, ctx: &mut Ctx<Self>) {
        self.settle_at = None;
        self.passes = 0;
        self.read(ctx);
    }

    fn look_up(&mut self, ask: &EntryFor, ctx: &mut Ctx<Self>) {
        self.resolve(ask.clone(), ctx);
    }

    /// An answer goes with its ask.
    fn forget(&mut self, _ask: &EntryFor, _ctx: &mut Ctx<Self>) {}

    fn resolve(&self, ask: EntryFor, ctx: &mut Ctx<Self>) {
        let backends = Arc::clone(&self.backends);
        let classes = self.classes.clone();
        ctx.spawn_blocking(
            move || {
                let found = resolve(&backends, &ask.app_id, classes);
                (ask, found)
            },
            Self::resolved,
        );
    }

    fn resolved(&mut self, (ask, found): (EntryFor, Resolved), ctx: &mut Ctx<Self>) {
        let Resolved {
            application,
            classes,
            signature,
        } = found;
        self.classes = classes;
        let changed = self
            .signature
            .replace(signature.clone())
            .is_some_and(|before| before != signature);
        let answer = application.map(|mut application| {
            let (launches, last_launch) = self.history.launches_of(&application.id);
            application.launches = launches;
            application.last_launch = last_launch;
            entry(&application)
        });
        ctx.answer(&ask, answer.unwrap_or_default());
        if changed {
            // the answers given from the old directories are asked again
            let others: Vec<EntryFor> = ctx
                .needs()
                .queries::<EntryFor>()
                .filter(|other| **other != ask)
                .cloned()
                .collect();
            for other in others {
                self.resolve(other, ctx);
            }
        }
    }

    /// Counts a launch that happened and writes the counts.
    fn launched(&mut self, launched: Option<String>, ctx: &mut Ctx<Self>) {
        let Some(id) = launched else {
            return;
        };
        self.history.record(&id, history::now());
        ctx.update(|state| {
            self.history.apply(&mut state.applications);
            state.revision = state.revision.wrapping_add(1);
        });
        let history = self.history.clone();
        Self::save(Lane::Counts, self.backends.state_file.clone(), history, ctx);
    }

    /// Writes `history` to `path` after the earlier write to the same file; the last one asked
    /// wins.
    fn save(target: Lane, path: Option<PathBuf>, history: History, ctx: &mut Ctx<Self>) {
        let Some(path) = path else {
            return;
        };
        // the write starts when its turn comes, not when it is asked
        ctx.spawn_in(
            target,
            async move { spawn_blocking(move || history.save(&path)).await },
            Self::saved,
        );
    }

    fn saved(&mut self, result: Result<io::Result<()>, JoinError>, _ctx: &mut Ctx<Self>) {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!(error = %error_chain(&error), "launch counts aren't saved"),
            Err(error) => warn!(error = %error_chain(&error), "launch counts aren't saved"),
        }
    }
}

/// The history at `path`, read on the blocking pool; empty without a path.
async fn load(path: Option<PathBuf>) -> Result<History, Error> {
    match path {
        Some(path) => spawn_blocking(move || History::load(&path))
            .await
            .map_err(|error| Error::Blocking(Box::new(error))),
        None => Ok(History::default()),
    }
}

/// One launch, on a call of its own.
struct Launching {
    backends: Arc<Backends>,
    starter: Starter,
    id: String,
    action: String,
    token: Option<String>,
}

impl Launching {
    /// Starts the application, read from its directory unless `listed` and then from `known`; the
    /// id when it started.
    async fn run(self, listed: bool, known: Option<Application>) -> Option<String> {
        let Self {
            backends,
            starter,
            id,
            action,
            token,
        } = self;
        let work = {
            let (backends, id, action) = (Arc::clone(&backends), id.clone(), action.clone());
            // reading an entry and looking for a terminal read the file system
            spawn_blocking(move || {
                let application = if listed {
                    known
                } else {
                    read_one(&backends, &id)
                };
                let Some(application) = application else {
                    warn!(id, "no such application to launch");
                    return None;
                };
                let invoked =
                    application.invocation(&action, backends.terminal.as_deref(), &backends.path);
                if invoked.is_none() {
                    warn!(id, action, "nothing to launch");
                }
                invoked
            })
        };
        let invocation = match work.await {
            Ok(invocation) => invocation?,
            Err(error) => {
                warn!(error = %error_chain(&error), "reading the application to launch");
                return None;
            }
        };
        if let Err(error) = starter.start(&id, &invocation, token).await {
            warn!(id, program = %invocation.program, error = %error_chain(&error), "launching failed");
            return None;
        }
        debug!(id, action, program = %invocation.program, "launched");
        Some(id)
    }
}

impl Watching {
    fn add(&mut self, directory: &Path) {
        if self.watched.contains(directory) {
            return;
        }
        match self.watch.add_entries(directory, Detail::Contents) {
            Ok(_watch) => {
                self.watched.insert(directory.to_owned());
            }
            // a missing directory is just empty
            Err(FileWatchError::Missing { .. }) => {}
            Err(error) => {
                warn!(error = %error_chain(&error), "an applications directory isn't followed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use atria_core::actor::Demand;
    use atria_core::definition::{Demanded, Service as _, Value, check_generated};

    use super::*;
    use crate::Invocation;

    fn entry_file(directory: &Path, file: &str, name: &str, rest: &str) {
        fs::create_dir_all(directory).unwrap();
        let content = format!("[Desktop Entry]\nType=Application\nName={name}\n{rest}");
        fs::write(directory.join(file), content).unwrap();
    }

    fn config(directory: &Path) -> (ApplicationsConfig, crate::Recorded) {
        let (starter, recorded) = Starter::recording();
        let backends = Backends {
            applications: vec![directory.join("applications")],
            state_file: Some(directory.join("state").join("applications.json")),
            launches_file: Some(directory.join("state").join("launches.json")),
            ..Backends::default()
        };
        (ApplicationsConfig::new(backends, starter), recorded)
    }

    fn asking(app_ids: &[&str]) -> Needs<Applications> {
        app_ids.iter().fold(Needs::default(), |needs, app_id| {
            needs.query(EntryFor {
                app_id: (*app_id).to_owned(),
            })
        })
    }

    fn reading() -> Needs<Applications> {
        Needs::default().read(ApplicationsView::APPLICATIONS)
    }

    #[test]
    fn the_generated_files_are_the_committed_ones() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Applications::definition(), &dir)
            .unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn the_windows_use_maps_to_the_demand() {
        let definition = Applications::definition();
        let nothing = definition.demand(&Demanded::default(), &mut |_| {});
        assert_eq!(nothing, Demand::default());

        let mut demanded = Demanded::default();
        demanded.read(ApplicationsView::APPLICATIONS);
        let list = definition.demand(&demanded, &mut |_| {});
        assert!(list.reads(ApplicationsView::APPLICATIONS));

        let call = |global, callback, arguments: Vec<Value>| {
            let mut demanded = Demanded::default();
            demanded.call(global, callback, arguments, 1.0);
            definition.demand(&demanded, &mut |_| {})
        };
        let searching = call(
            "Applications",
            "search",
            vec![Value::from("ed"), Value::Number(8.0)],
        );
        assert!(
            searching.reads(ApplicationsView::APPLICATIONS),
            "a call of `search` reads the applications"
        );
        let ranking = call(
            "LaunchSearch",
            "search",
            vec![Value::from("ed"), Value::List(vec![]), Value::Number(8.0)],
        );
        assert!(
            ranking.reads(ApplicationsView::APPLICATIONS),
            "a call of `LaunchSearch.search` reads the applications too"
        );
        let items_only = call(
            "LaunchSearch",
            "search-items",
            vec![Value::from("ed"), Value::List(vec![]), Value::Number(8.0)],
        );
        assert_eq!(
            items_only,
            Demand::default(),
            "a call of `LaunchSearch.search-items` never reads the applications"
        );

        let mut demanded = Demanded::default();
        demanded.call("Applications", "entry-for", vec![Value::from("code")], 1.0);
        demanded.call("Applications", "entry-for", vec![Value::from("code")], 1.0);
        let asked = definition.demand(&demanded, &mut |_| {});
        assert_eq!(asked.queries::<EntryFor>().count(), 1, "an ask counts once");
    }

    #[test]
    fn work_is_a_table_of_needs() {
        let watching = ["a", "", "b"].iter().fold(reading(), |needs, app_id| {
            needs.query(EntryFor {
                app_id: (*app_id).to_owned(),
            })
        });
        let rows: [(Needs<Applications>, Vec<&str>); 3] = [
            (Needs::default(), vec![]),
            (reading(), vec!["applications[()](held, ())"]),
            (
                watching,
                vec![
                    "applications[()](held, ())",
                    "entry[EntryFor { app_id: \"a\" }](held, ())",
                    "entry[EntryFor { app_id: \"b\" }](held, ())",
                ],
            ),
        ];
        for (needs, expected) in rows {
            let (config, _recorded) = config(Path::new("/nonexistent"));
            let actor = Applications {
                backends: Arc::new(config.backends),
                starter: config.starter,
                history: History::default(),
                items: History::default(),
                classes: None,
                signature: None,
                watching: None,
                below: Vec::new(),
                settle_at: None,
                read_id: 0,
                passes: 0,
            };
            assert_eq!(actor.work(&needs).described(), expected);
        }
    }

    #[tokio::test]
    async fn a_launch_is_a_method_whose_call_settles_into_the_ctx() {
        let directory = tempfile::tempdir().unwrap();
        entry_file(
            &directory.path().join("applications"),
            "editor.desktop",
            "Editor",
            "Exec=editor %F\n",
        );
        let (config, recorded) = config(directory.path());
        let mut ctx = Ctx::detached();
        let mut applications = Applications::start(&config, &mut ctx).await.unwrap();

        let launch = |id: &str| Launch {
            application_id: id.to_owned(),
            action_id: String::new(),
            token: Some("token-1".to_owned()),
        };
        applications.launch(launch("missing.desktop"), &mut ctx);
        applications.launch(launch("editor.desktop"), &mut ctx);
        Ctx::settle(&mut applications, &mut ctx).await.unwrap();

        assert_eq!(
            recorded.all(),
            [Invocation {
                program: "editor".to_owned(),
                arguments: vec![],
                directory: None
            }]
        );
        assert_eq!(recorded.tokens(), [Some("token-1".to_owned())]);
        assert_eq!(
            ctx.published().revision,
            1,
            "only the launch that happened counts"
        );
        assert_eq!(applications.history.launches_of("editor.desktop").0, 1);
    }

    #[tokio::test]
    async fn an_app_id_is_looked_up_and_answered_without_the_list() {
        let directory = tempfile::tempdir().unwrap();
        let apps = directory.path().join("applications");
        entry_file(
            &apps,
            "code.desktop",
            "Code",
            "Exec=code\nStartupWMClass=Code-OSS\n",
        );
        let (config, _recorded) = config(directory.path());
        let mut ctx = Ctx::detached();
        ctx.set_needs(&asking(&["code", "code-oss", "none"]));
        let mut applications = Applications::start(&config, &mut ctx).await.unwrap();
        for app_id in ["code", "code-oss", "none"] {
            applications.look_up(
                &EntryFor {
                    app_id: app_id.to_owned(),
                },
                &mut ctx,
            );
        }
        Ctx::settle(&mut applications, &mut ctx).await.unwrap();

        let name = |app_id: &str| {
            ctx.answer_of(&EntryFor {
                app_id: app_id.to_owned(),
            })
            .map(|entry| entry.name.clone())
        };
        assert_eq!(name("code").as_deref(), Some("Code"));
        assert_eq!(name("code-oss").as_deref(), Some("Code"));
        assert_eq!(name("none").as_deref(), Some(""));
        assert!(
            ctx.published().applications.is_empty(),
            "the list stays unread"
        );
    }
}
