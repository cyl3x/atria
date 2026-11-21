//! The [`Sources`] service: every source a counting window's binding asks about is read while it
//! is asked, by a command that runs, a command that is followed, or a file that is read and
//! watched, and answered with its value and availability.
//!
//! # Notes
//!
//! - **Work by use:** a source is a held item for as long as an `output` call asks about it; a
//!   followed command is a process item of its own, an interval a timer, and the files' watches
//!   one source, declared only while one is placed. Without an ask nothing runs.
//! - **Reads** of a command run on a task that ends with the command's timeout, with the source
//!   or with the run, whichever comes first; a file is read on the blocking pool after a check
//!   that it is a regular file. A tick or a change that finds the previous read running waits for
//!   it; `Sources.refresh` and a change of a watched file read once more when it ends.
//! - **Failures** are logged at `warn`, once for each reason a source fails with; its value stays. A command that isn't there
//!   waits for a refresh, a file that isn't there for its name to appear, a followed command that
//!   ends starts again after a backoff, and a read that failed another way is tried again after
//!   one (500 ms, doubling up to 30 s).

use std::collections::HashMap;
use std::path::PathBuf;
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Ctx, DemandOf, ProcessEvent, Work};
use atria_core::definition::service;
use atria_core::{
    EntryChange, FileEvent, FileWatch, FileWatchError, Process, Recover, Recovery, WatchId,
};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::source::{COMMAND_TIMEOUT, Failure, Spec, file_path, place, read_file};
use crate::user_dirs;
use crate::view::{Output, Refresh, SourceFailureReason, SourceOutput, SourcesState, SourcesView};

/// Why a followed command's item starts it again.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The command ended or couldn't be read.
    #[error("following the command")]
    Follow(#[source] atria_core::ProcessError),
}

impl Recover for Error {
    /// The item backs off alone: the other sources go on.
    fn recovery(&self) -> Recovery {
        Recovery::Backoff
    }
}

/// What a source's row holds.
#[derive(Debug, Default)]
struct Row {
    value: String,
    /// Why it has no value; `None` while it runs.
    failure: Option<SourceFailureReason>,
    /// The read that runs, with the handle whose drop ends it.
    reading: Option<(u64, oneshot::Sender<()>)>,
    /// A refresh or a change came while a read ran: read once more when it ends.
    again: bool,
    /// Waiting for a refresh: a command that isn't there, or a file that isn't a regular file.
    parked: bool,
    /// Which run of a followed command it is; a refresh of one that ended asks for a new run.
    generation: u64,
    /// How many reads in a row failed, for the backoff.
    failures: u32,
    retry_at: Option<Instant>,
    watch: Option<Watched>,
}

/// A file's watch, which a source places before its first read.
#[derive(Debug)]
struct Watched {
    watch: FileWatch,
    id: WatchId,
}

/// What a read gave: the source, which read it, and what it found, `None` when it was ended.
type Read = (Spec, u64, Option<Result<String, Failure>>);

/// A change a source's watch saw.
type Seen = (Spec, Result<FileEvent, FileWatchError>);

/// The sources service.
#[derive(Debug, Default)]
pub struct Sources {
    rows: HashMap<Spec, Row>,
    /// Numbers the reads, so a result of one that was ended is told from the current one.
    reads: u64,
    /// The home directory, `$HOME`; empty when it isn't set.
    home: String,
    /// `user-dirs.dirs`, and its watch while a counting window reads the folders.
    user_dirs_file: PathBuf,
    user_dirs_watch: Option<Watched>,
}

#[service(
    state = SourcesState,
    view = SourcesView,
    queries(Output)
)]
impl Sources {
    fn start((): &(), ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        ctx.publish(SourcesState::default());
        let home = std::env::var("HOME").unwrap_or_default();
        let config_home = std::env::var("XDG_CONFIG_HOME").ok();
        Ok(Self {
            user_dirs_file: user_dirs::file_in(&home, config_home.as_deref()),
            home,
            ..Self::default()
        })
    }

    /// Each source asked about is held, with what its kind needs: a process for a followed
    /// command, a timer for an interval that isn't parked. The watches of files are one source,
    /// and a retry timer waits for the earliest failed read.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if demand.reads(SourcesView::USER_DIRS) {
            work.held("user-dirs", Self::user_dirs_begin, Self::user_dirs_end);
        }
        if self.user_dirs_watch.is_some() {
            work.source(
                "user-dirs-watch",
                Self::poll_user_dirs_watch,
                Self::user_dirs_changed,
            );
        }
        if self.rows.values().any(|row| row.watch.is_some()) {
            work.source("files", Self::poll_watches, Self::watched);
        }
        for ask in demand.queries::<Output>() {
            let spec = &ask.source;
            work.held_with("source", spec.clone(), (), Self::begin, Self::end);
            let row = self.rows.get(spec);
            if !spec.is_readable() {
                continue;
            }
            if spec.follows() {
                let generation = row.map_or(0, |row| row.generation);
                work.process(
                    "follower",
                    (spec.clone(), generation),
                    Process::shell(&spec.command).input(&spec.input.0),
                    Self::followed,
                );
            } else if !spec.interval.0.is_zero() && !row.is_some_and(|row| row.parked) {
                work.every_with(
                    "interval",
                    spec.clone(),
                    spec.interval.0,
                    spec.clone(),
                    Self::tick,
                );
            }
        }
        work.at(
            "retries",
            self.rows.values().filter_map(|row| row.retry_at).min(),
            Self::retry,
        );
        work
    }

    #[action]
    fn refresh(&mut self, Refresh { source }: Refresh, ctx: &mut Ctx<Self>) {
        let Some(row) = self.rows.get_mut(&source) else {
            return;
        };
        if source.follows() {
            // one that runs needs nothing; one that ended for good starts again
            if std::mem::take(&mut row.parked) {
                row.generation += 1;
            }
            return;
        }
        row.parked = false;
        self.read(&source, ctx);
    }
}

impl Sources {
    /// A source is asked about: its row is made and its first read starts, once its watch is
    /// placed, so a change in between isn't missed. A source with nothing to read isn't started.
    fn begin(&mut self, spec: &Spec, ctx: &mut Ctx<Self>) {
        if !spec.is_readable() {
            warn!(
                reason = SourceFailureReason::NotConfigured.line(),
                "a source can't be read"
            );
            return;
        }
        let mut row = Row::default();
        if spec.watch && !spec.file.is_empty() {
            row.watch = watch_of(spec, &self.home, None);
        }
        self.rows.insert(spec.clone(), row);
        // an interval's first tick reads at once; a followed command reports for itself
        if spec.interval.0.is_zero() && !spec.follows() {
            self.read(spec, ctx);
        }
    }

    /// A counting window reads the folders: the file is watched, then read, so a change in
    /// between isn't missed.
    fn user_dirs_begin(&mut self, ctx: &mut Ctx<Self>) {
        self.place_user_dirs_watch();
        self.read_user_dirs(ctx);
    }

    /// No window reads the folders any more: the watch goes, the last value stays.
    fn user_dirs_end(&mut self, _ctx: &mut Ctx<Self>) {
        self.user_dirs_watch = None;
    }

    fn place_user_dirs_watch(&mut self) {
        let (mut watch, earlier) = match self.user_dirs_watch.take() {
            Some(Watched { watch, id }) => (watch, Some(id)),
            None => match FileWatch::new() {
                Ok(watch) => (watch, None),
                Err(error) => {
                    warn!(%error, "can't watch the user directories' file");
                    return;
                }
            },
        };
        match place(&mut watch, &self.user_dirs_file, true, earlier) {
            Ok(id) => self.user_dirs_watch = Some(Watched { watch, id }),
            Err(error) => warn!(%error, "can't watch the user directories' file"),
        }
    }

    fn poll_user_dirs_watch(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<FileEvent, FileWatchError>> {
        match &mut self.user_dirs_watch {
            Some(watched) => watched.watch.poll_event(cx),
            None => Poll::Pending,
        }
    }

    fn user_dirs_changed(&mut self, event: Result<FileEvent, FileWatchError>, ctx: &mut Ctx<Self>) {
        match event {
            Ok(FileEvent::Entry {
                change: EntryChange::Changed,
                ..
            }) => {}
            Ok(_) => self.place_user_dirs_watch(),
            Err(error) => {
                warn!(%error, "the user directories' file isn't watched any more");
                self.user_dirs_watch = None;
            }
        }
        self.read_user_dirs(ctx);
    }

    /// Reads the file on the blocking pool; a file that isn't there gives the defaults.
    fn read_user_dirs(&mut self, ctx: &mut Ctx<Self>) {
        let file = self.user_dirs_file.clone();
        ctx.spawn(
            async move {
                atria_core::spawn_blocking(move || read_file(&file).unwrap_or_default())
                    .await
                    .unwrap_or_default()
            },
            Self::user_dirs_read,
        );
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "a handler takes the result of its call"
    )]
    fn user_dirs_read(&mut self, text: String, ctx: &mut Ctx<Self>) {
        let dirs = user_dirs::parse(&text, &self.home);
        ctx.update(|state| state.user_dirs = dirs);
    }

    /// No counting window asks about the source any more: its read, watch and value go.
    fn end(&mut self, spec: &Spec, _ctx: &mut Ctx<Self>) {
        self.rows.remove(spec);
    }

    fn tick(&mut self, spec: &Spec, ctx: &mut Ctx<Self>) {
        if self.rows.get(spec).is_some_and(|row| row.reading.is_none()) {
            self.read(spec, ctx);
        }
    }

    /// Reads the source, or once more after the read that runs.
    fn read(&mut self, spec: &Spec, ctx: &mut Ctx<Self>) {
        let Some(row) = self.rows.get_mut(spec) else {
            return;
        };
        if row.reading.is_some() {
            row.again = true;
            return;
        }
        self.reads += 1;
        let serial = self.reads;
        let (ended, cancelled) = oneshot::channel();
        row.reading = Some((serial, ended));
        ctx.spawn(
            read_source(spec.clone(), self.home.clone(), serial, cancelled),
            Self::read_done,
        );
    }

    fn read_done(&mut self, (spec, serial, found): Read, ctx: &mut Ctx<Self>) {
        let Some(row) = self.rows.get_mut(&spec) else {
            return;
        };
        if row.reading.as_ref().map(|(current, _)| *current) != Some(serial) {
            return;
        }
        row.reading = None;
        let again = std::mem::take(&mut row.again);
        match found {
            // its source left meanwhile
            None => return,
            Some(Ok(text)) => {
                text.trim().clone_into(&mut row.value);
                row.failure = None;
                row.failures = 0;
                row.retry_at = None;
                row.parked = false;
                if !spec.watch {
                    row.watch = None;
                }
            }
            Some(Err(failure)) => self.failed(&spec, &failure),
        }
        self.answer(&spec, ctx);
        if again {
            self.read(&spec, ctx);
        }
    }

    /// What a failed read leaves: the reason, and a retry after a backoff, or a wait for a
    /// refresh, or for the file's name to appear.
    fn failed(&mut self, spec: &Spec, failure: &Failure) {
        debug!(detail = failure.detail, "a source's read failed");
        let Some(row) = self.rows.get_mut(spec) else {
            return;
        };
        warn_once(row.failure, failure.reason);
        row.failure = Some(failure.reason);
        row.retry_at = failure.retry.then(|| {
            let wait = backoff(row.failures);
            row.failures = row.failures.saturating_add(1);
            Instant::now() + wait
        });
        let waits_for_file = failure.is_missing() && !spec.file.is_empty();
        row.parked = !failure.retry && !waits_for_file;
        if waits_for_file {
            // its name appearing, even under a directory that isn't there yet
            row.watch = watch_of(spec, &self.home, row.watch.take());
        }
    }

    /// The failed reads that are due again.
    fn retry(&mut self, ctx: &mut Ctx<Self>) {
        let now = Instant::now();
        let due: Vec<Spec> = self
            .rows
            .iter_mut()
            .filter(|(_, row)| row.retry_at.is_some_and(|at| at <= now))
            .map(|(spec, row)| {
                row.retry_at = None;
                spec.clone()
            })
            .collect();
        for spec in due {
            self.read(&spec, ctx);
        }
    }

    fn poll_watches(&mut self, cx: &mut Context<'_>) -> Poll<Seen> {
        for (spec, row) in &mut self.rows {
            if let Some(watched) = &mut row.watch
                && let Poll::Ready(event) = watched.watch.poll_event(cx)
            {
                return Poll::Ready((spec.clone(), event));
            }
        }
        Poll::Pending
    }

    /// A change in a watched directory: the name appearing, disappearing or being written. The
    /// watch is placed again when a name came or went, which follows a path down to the file.
    fn watched(&mut self, (spec, event): Seen, ctx: &mut Ctx<Self>) {
        let Some(row) = self.rows.get_mut(&spec) else {
            return;
        };
        match event {
            Ok(FileEvent::Entry {
                change: EntryChange::Changed,
                ..
            }) => {}
            Ok(_) => row.watch = watch_of(&spec, &self.home, row.watch.take()),
            Err(error) => {
                warn!(%error, "a file's watch failed; the file isn't watched any more");
                row.watch = None;
            }
        }
        self.read(&spec, ctx);
    }

    /// A line or the end of a followed command.
    fn followed(
        &mut self,
        (spec, _generation): &(Spec, u64),
        event: ProcessEvent,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some(row) = self.rows.get_mut(spec) else {
            return Ok(());
        };
        let ended = match event {
            ProcessEvent::Started(_) => {
                row.failure = None;
                None
            }
            ProcessEvent::Line(line) => {
                line.trim().clone_into(&mut row.value);
                row.failure = None;
                None
            }
            ProcessEvent::Ended(error) => {
                let failure = Failure::of_process(&error);
                debug!(detail = failure.detail, "a followed command ended");
                warn_once(row.failure, failure.reason);
                row.failure = Some(failure.reason);
                row.parked = !failure.retry;
                Some((failure.retry, error))
            }
        };
        self.answer(spec, ctx);
        match ended {
            Some((true, error)) => Err(Error::Follow(error)),
            _ => Ok(()),
        }
    }

    fn answer(&self, spec: &Spec, ctx: &mut Ctx<Self>) {
        let Some(row) = self.rows.get(spec) else {
            return;
        };
        // a failed source keeps the value it had
        if row.failure.is_none() {
            ctx.answer(
                &Output {
                    source: spec.clone(),
                },
                SourceOutput {
                    text: row.value.clone(),
                },
            );
        }
    }
}

/// Logs a failure at `warn` when the source didn't fail for the same reason before: a source
/// that keeps failing is tried again every few seconds. What the system said stays in the debug
/// log, since a command's own words may quote what it was given.
fn warn_once(before: Option<SourceFailureReason>, reason: SourceFailureReason) {
    if before != Some(reason) {
        warn!(reason = reason.line(), "a source has no value");
    }
}

/// The wait before the retry after `failures` failed reads in a row: 500 ms, doubling, at most
/// 30 s.
fn backoff(failures: u32) -> Duration {
    Duration::from_millis(500)
        .saturating_mul(1 << failures.min(6))
        .min(Duration::from_secs(30))
}

/// The watch for a file source, placed again from `earlier`'s; `None` for a source with no file
/// or when watching fails, which is logged: the source then reads at its interval and on refresh.
fn watch_of(spec: &Spec, home: &str, earlier: Option<Watched>) -> Option<Watched> {
    let file = file_path(&spec.file, home);
    let (mut watch, earlier) = match earlier {
        Some(Watched { watch, id }) => (watch, Some(id)),
        None => match FileWatch::new() {
            Ok(watch) => (watch, None),
            Err(error) => {
                warn!(%error, "can't watch a file");
                return None;
            }
        },
    };
    match place(&mut watch, &file, spec.watch, earlier) {
        Ok(id) => Some(Watched { watch, id }),
        Err(error) => {
            warn!(%error, "can't watch a file");
            None
        }
    }
}

/// Reads `spec` once, unless `cancelled` is dropped meanwhile.
async fn read_source(
    spec: Spec,
    home: String,
    serial: u64,
    cancelled: oneshot::Receiver<()>,
) -> Read {
    let read = async {
        if spec.file.is_empty() {
            return Process::shell(&spec.command)
                .input(&spec.input.0)
                .run(COMMAND_TIMEOUT)
                .await
                .map(|output| output.stdout)
                .map_err(|error| Failure::of_process(&error));
        }
        let file = file_path(&spec.file, &home);
        match atria_core::spawn_blocking(move || read_file(&file)).await {
            Ok(read) => read.map_err(|error| Failure::of_read(&error)),
            Err(error) => Err(Failure::of_read(&std::io::Error::other(error))),
        }
    };
    let found = tokio::select! {
        _ended = cancelled => None,
        found = read => Some(found),
    };
    (spec, serial, found)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::{AnyQuery, Demanded, Service as _, Value, Wants, check_generated};

    use super::*;
    use crate::source::Interval;

    fn spec(command: &str) -> Spec {
        Spec {
            command: command.into(),
            file: String::new(),
            interval: Interval(Duration::ZERO),
            watch: false,
            follow: false,
            input: crate::source::Input::default(),
        }
    }

    fn asking(sources: &[&Spec]) -> DemandOf<Sources> {
        Demand {
            wants: Wants::default(),
            queries: sources
                .iter()
                .map(|source| {
                    AnyQuery::new(Output {
                        source: (*source).clone(),
                    })
                })
                .collect(),
        }
    }

    fn output(source: &Spec) -> Output {
        Output {
            source: source.clone(),
        }
    }

    async fn started() -> (Sources, Ctx<Sources>) {
        let mut ctx = Ctx::detached();
        let sources = Sources::start(&(), &mut ctx).await.unwrap();
        (sources, ctx)
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Sources::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn what_a_window_asks_reaches_the_demand() {
        let definition = Sources::definition();
        let mut demanded = Demanded::default();
        demanded.call(
            "Sources",
            "output",
            vec![Value::record([
                ("command", "uname -r".into()),
                ("file", "".into()),
                ("interval", Value::Number(0.0)),
                ("follow", false.into()),
                ("watch", false.into()),
                ("input", "".into()),
            ])],
            1.0,
        );
        let demand = definition.demand(&demanded, &mut |_| {});
        assert_eq!(
            demand
                .queries::<Output>()
                .map(|ask| ask.source.command.as_str())
                .collect::<Vec<_>>(),
            ["uname -r"]
        );
    }

    #[tokio::test]
    async fn work_for_is_a_table_of_demand_and_rows() {
        let (mut sources, mut ctx) = started().await;
        let command = spec("echo 1");
        let nothing = spec("");
        let followed = Spec {
            follow: true,
            ..spec("tail")
        };
        let ticking = Spec {
            interval: Interval(Duration::from_secs(5)),
            ..spec("date")
        };
        let held = |source: &Spec| format!("source[{source:?}](held, ())");
        let cases = [
            (asking(&[]), vec![]),
            (asking(&[&command]), vec![held(&command)]),
            (asking(&[&nothing]), vec![held(&nothing)]),
            (
                asking(&[&followed]),
                vec![
                    held(&followed),
                    format!("follower[({followed:?}, 0)](process)"),
                ],
            ),
            (
                asking(&[&ticking, &command]),
                vec![
                    held(&ticking),
                    format!("interval[{ticking:?}](5s, {ticking:?})"),
                    held(&command),
                ],
            ),
        ];
        for (demand, expected) in cases {
            assert_eq!(sources.work_for(&demand).described(), expected);
        }

        // a source whose command isn't there waits for a refresh: its timer is gone
        sources.rows.insert(
            ticking.clone(),
            Row {
                parked: true,
                ..Row::default()
            },
        );
        assert_eq!(
            sources.work_for(&asking(&[&ticking])).described(),
            vec![held(&ticking)]
        );
        // a source that ended for good starts again under a new key, and a failed read has a retry
        sources.rows.insert(
            followed.clone(),
            Row {
                generation: 3,
                retry_at: Some(Instant::now()),
                ..Row::default()
            },
        );
        ctx.set_demand(asking(&[&followed]));
        assert_eq!(
            sources.work_for(&asking(&[&followed])).described(),
            vec![
                held(&followed),
                format!("follower[({followed:?}, 3)](process)"),
                "retries(at)".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn a_file_under_the_home_directory_is_read_from_a_leading_tilde() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("note"), " 5 \n").unwrap();
        let from_home = Spec {
            file: "~/note".into(),
            ..spec("")
        };
        let (_kept, cancelled) = oneshot::channel();
        let (_, _, found) =
            read_source(from_home, home.path().display().to_string(), 1, cancelled).await;
        assert_eq!(found.unwrap().unwrap(), " 5 \n");
    }

    #[tokio::test]
    async fn the_files_watches_are_one_source_declared_while_one_is_placed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("value");
        fs::write(&path, "1").unwrap();
        let (mut sources, mut ctx) = started().await;
        let watched = Spec {
            file: path.display().to_string(),
            watch: true,
            ..spec("")
        };
        ctx.set_demand(asking(&[&watched]));
        assert!(
            !sources
                .work_for(&asking(&[]))
                .described()
                .contains(&"files".to_owned())
        );
        sources.begin(&watched, &mut ctx);
        assert_eq!(
            sources.work_for(&asking(&[])).described(),
            vec!["files".to_owned()]
        );
        sources.end(&watched, &mut ctx);
        assert_eq!(
            sources.work_for(&asking(&[])).described(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn the_user_dirs_are_read_and_followed_while_a_window_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("user-dirs.dirs");
        fs::write(&file, "XDG_PICTURES_DIR=\"$HOME/Bilder\"\n").unwrap();
        let (mut sources, mut ctx) = started().await;
        sources.home = "/home/ann".to_owned();
        sources.user_dirs_file = file.clone();
        let reading = Demand::default().read(SourcesView::USER_DIRS);
        assert_eq!(
            sources.work_for(&asking(&[])).described(),
            Vec::<String>::new()
        );
        assert_eq!(
            sources.work_for(&reading).described(),
            ["user-dirs[()](held, ())"]
        );

        sources.user_dirs_begin(&mut ctx);
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        let dirs = ctx.published().user_dirs.clone();
        assert_eq!(dirs.pictures, "/home/ann/Bilder");
        assert_eq!(dirs.music, "/home/ann/Music");
        assert_eq!(
            sources.work_for(&reading).described(),
            ["user-dirs[()](held, ())", "user-dirs-watch"]
        );

        fs::write(&file, "XDG_PICTURES_DIR=\"$HOME/Fotos\"\n").unwrap();
        let event = std::future::poll_fn(|cx| sources.poll_user_dirs_watch(cx)).await;
        sources.user_dirs_changed(event, &mut ctx);
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        assert_eq!(ctx.published().user_dirs.pictures, "/home/ann/Fotos");

        sources.user_dirs_end(&mut ctx);
        assert_eq!(
            sources.work_for(&asking(&[])).described(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn a_source_is_starting_when_asked_and_has_its_value_once_read() {
        let (mut sources, mut ctx) = started().await;
        let echo = spec("echo ' 5 '");
        ctx.set_demand(asking(&[&echo]));
        sources.begin(&echo, &mut ctx);
        assert!(
            ctx.answer_of(&output(&echo)).is_none(),
            "no value yet: the answer is the default"
        );
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        let read = ctx.answer_of(&output(&echo)).cloned().unwrap();
        assert_eq!(read.text, "5");
        assert_eq!(sources.rows[&echo].failure, None);
    }

    #[tokio::test]
    async fn the_result_of_a_read_that_was_ended_is_dropped() {
        let (mut sources, mut ctx) = started().await;
        let slow = spec("sleep 60; echo late");
        ctx.set_demand(asking(&[&slow]));
        sources.begin(&slow, &mut ctx);
        // the source leaves while its command runs, and comes back before the old read's
        // result: the new row is the new read's
        sources.end(&slow, &mut ctx);
        sources.begin(&slow, &mut ctx);
        assert_eq!(
            sources
                .rows
                .get(&slow)
                .and_then(|row| row.reading.as_ref())
                .map(|(serial, _)| *serial),
            Some(2)
        );
        sources.end(&slow, &mut ctx);
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        assert!(sources.rows.is_empty());
    }

    #[tokio::test]
    async fn a_refresh_during_a_read_reads_once_more_when_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let (mut sources, mut ctx) = started().await;
        let counting = spec(&format!("echo run >> {}; echo ok", runs.display()));
        ctx.set_demand(asking(&[&counting]));
        sources.begin(&counting, &mut ctx);
        sources.refresh(
            Refresh {
                source: counting.clone(),
            },
            &mut ctx,
        );
        sources.refresh(
            Refresh {
                source: counting.clone(),
            },
            &mut ctx,
        );
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 2);
    }

    #[tokio::test]
    async fn a_refresh_starts_a_followed_command_that_ended_for_good_again() {
        let (mut sources, mut ctx) = started().await;
        let followed = Spec {
            follow: true,
            ..spec("atria-no-such-command")
        };
        ctx.set_demand(asking(&[&followed]));
        sources.begin(&followed, &mut ctx);
        let refresh = || Refresh {
            source: followed.clone(),
        };
        // it runs: a refresh changes nothing
        sources.refresh(refresh(), &mut ctx);
        assert_eq!(sources.rows[&followed].generation, 0);
        let error = atria_core::ProcessError::NotRunnable {
            command: "atria-no-such-command".into(),
            stderr: String::new(),
        };
        let ended = sources.followed(&(followed.clone(), 0), ProcessEvent::Ended(error), &mut ctx);
        assert!(
            ended.is_ok(),
            "a command that isn't there isn't started again by itself"
        );
        assert_eq!(
            sources.rows[&followed].failure,
            Some(SourceFailureReason::NotFound)
        );
        sources.refresh(refresh(), &mut ctx);
        assert_eq!(sources.rows[&followed].generation, 1);
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_text_until_it_works_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("value");
        fs::write(&file, "7").unwrap();
        let (mut sources, mut ctx) = started().await;
        let reading = Spec {
            file: file.display().to_string(),
            ..spec("")
        };
        ctx.set_demand(asking(&[&reading]));
        sources.begin(&reading, &mut ctx);
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        let text = |ctx: &Ctx<Sources>| ctx.answer_of(&output(&reading)).map(|o| o.text.clone());
        let reason = |sources: &Sources| sources.rows[&reading].failure;
        assert_eq!((text(&ctx).as_deref(), reason(&sources)), (Some("7"), None));

        fs::remove_file(&file).unwrap();
        sources.refresh(
            Refresh {
                source: reading.clone(),
            },
            &mut ctx,
        );
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        assert_eq!(
            (text(&ctx).as_deref(), reason(&sources)),
            (Some("7"), Some(SourceFailureReason::NotFound)),
            "the text outlives the failure"
        );

        fs::write(&file, "7").unwrap();
        sources.refresh(
            Refresh {
                source: reading.clone(),
            },
            &mut ctx,
        );
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        assert_eq!(
            (text(&ctx).as_deref(), reason(&sources)),
            (Some("7"), None),
            "the same text again ends the failure"
        );

        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        sources.refresh(
            Refresh {
                source: reading.clone(),
            },
            &mut ctx,
        );
        Ctx::settle(&mut sources, &mut ctx).await.unwrap();
        assert_eq!(reason(&sources), Some(SourceFailureReason::NotSupported));
    }

    #[tokio::test]
    async fn a_source_with_nothing_to_read_has_no_row_and_no_answer() {
        let (mut sources, mut ctx) = started().await;
        let nothing = spec("");
        ctx.set_demand(asking(&[&nothing]));
        sources.begin(&nothing, &mut ctx);
        assert!(sources.rows.is_empty());
        assert!(ctx.answer_of(&output(&nothing)).is_none());
    }

    #[test]
    fn a_failed_read_waits_longer_each_time_up_to_half_a_minute() {
        let waits: Vec<u64> = [0, 1, 2, 5, 6, 7, 40]
            .map(|failures| backoff(failures).as_millis().try_into().unwrap())
            .to_vec();
        assert_eq!(waits, [500, 1000, 2000, 16_000, 30_000, 30_000, 30_000]);
    }
}
