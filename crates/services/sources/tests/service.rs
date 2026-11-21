//! The sources service on the actor runtime: a source runs, is read and answered while a window
//! asks about it, and goes when none does. Real time and real processes and files, in temporary
//! directories; each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use atria_core::actor::{Demand, DemandOf, SnapshotOf};
use atria_core::definition::{AnyQuery, Wants};
use atria_sources::{Input, Interval, Output, Refresh, SourceOutput, Sources, Spec};
use atria_test_support::{Running, until};
use tempfile::tempdir;
use tokio::task::LocalSet;
use tokio::time::timeout;

/// A wait for something that shouldn't happen.
const QUIET: Duration = Duration::from_millis(800);

fn spec(command: &str) -> Spec {
    Spec {
        command: command.into(),
        file: String::new(),
        interval: Interval(Duration::ZERO),
        watch: false,
        follow: false,
        input: Input::default(),
    }
}

fn file(path: &Path) -> Spec {
    Spec {
        file: path.display().to_string(),
        ..spec("")
    }
}

fn following(command: &str) -> Spec {
    Spec {
        follow: true,
        ..spec(command)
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

fn start() -> Running<Sources> {
    Running::start(())
}

/// What the service answers for `source`: `None` while pending.
fn answer(snapshot: &SnapshotOf<Sources>, source: &Spec) -> Option<SourceOutput> {
    snapshot
        .answer_of(&Output {
            source: source.clone(),
        })
        .cloned()
}

fn text(snapshot: &SnapshotOf<Sources>, source: &Spec) -> Option<String> {
    answer(snapshot, source).map(|answer| answer.text)
}

/// Whether the source has a value.
fn works(snapshot: &SnapshotOf<Sources>, source: &Spec) -> bool {
    answer(snapshot, source).is_some()
}

/// A moment for a read that fails without a trace in the state: the log is all that says so.
async fn tried(running: &Running<Sources>) {
    running.settled().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
}

fn alive(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
        .is_ok_and(|stat| !stat.contains(") Z "))
}

async fn gone(pid: &str) -> bool {
    for _ in 0..250 {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

#[tokio::test]
async fn an_asked_source_runs_and_is_read_until_it_isnt_asked_about() {
    local!(async {
        let dir = tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let mut running = start();
        let followed = following(&format!(
            "sleep 60 & echo $! > {}; echo 42; wait",
            pidfile.display()
        ));
        running.mailbox.demand(asking(&[&followed]));
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &followed).is_some_and(|text| text == "42")
        })
        .await;
        let pid = fs::read_to_string(&pidfile).unwrap();
        assert!(alive(&pid));

        running.mailbox.demand(asking(&[]));
        until(&mut running.snapshot, |snapshot| {
            answer(snapshot, &followed).is_none()
        })
        .await;
        assert!(gone(&pid).await, "the source outlived its last ask");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn an_asked_source_is_busy_until_read_and_each_source_has_its_own_answer() {
    local!(async {
        let mut running = start();
        let (b, a) = (spec("echo 1"), spec("echo 2"));
        running.mailbox.demand(asking(&[&b, &a]));
        let both = until(&mut running.snapshot, |snapshot| {
            [&b, &a].iter().all(|source| works(snapshot, source))
        })
        .await;
        assert_eq!(text(&both, &b).as_deref(), Some("1"));
        assert_eq!(text(&both, &a).as_deref(), Some("2"));
        assert_eq!(
            answer(&both, &spec("other")),
            None,
            "a source nobody asks about is pending"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_source_with_nothing_to_read_has_no_answer_and_is_not_started() {
    local!(async {
        let running = start();
        let nothing = spec("");
        running.mailbox.demand(asking(&[&nothing]));
        tried(&running).await;
        assert_eq!(answer(&running.snapshot.borrow(), &nothing), None);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_source_that_stays_asked_about_keeps_running_and_the_one_dropped_loses_its_value() {
    local!(async {
        let dir = tempdir().unwrap();
        let runs = dir.path().join("runs");
        let mut running = start();
        let x = spec("echo 1");
        let y = spec(&format!("echo run >> {}; echo y", runs.display()));
        running.mailbox.demand(asking(&[&x, &y]));
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &x).as_deref() == Some("1") && text(snapshot, &y).as_deref() == Some("y")
        })
        .await;

        let z = spec("echo z");
        running.mailbox.demand(asking(&[&y, &z]));
        let again = until(&mut running.snapshot, |snapshot| {
            text(snapshot, &z).as_deref() == Some("z")
        })
        .await;
        assert_eq!(answer(&again, &x), None, "x left with its value");
        assert_eq!(text(&again, &y).as_deref(), Some("y"), "y kept its value");
        assert_eq!(
            fs::read_to_string(&runs).unwrap().lines().count(),
            1,
            "y was read once, not started again"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_followed_command_that_ends_runs_again_after_the_backoff() {
    local!(async {
        let dir = tempdir().unwrap();
        let runs = dir.path().join("runs");
        let running = start();
        let source = following(&format!("echo run >> {}; echo hi; exit 1", runs.display()));
        running.mailbox.demand(asking(&[&source]));

        let count = || fs::read_to_string(&runs).map_or(0, |text| text.lines().count());
        let mut first = None;
        let started = Instant::now();
        while count() < 2 {
            assert!(started.elapsed() < Duration::from_secs(4), "no second run");
            first = first.or_else(|| (count() == 1).then(Instant::now));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let gap = first.unwrap().elapsed();
        assert!(gap >= Duration::from_millis(350), "no backoff: {gap:?}");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_refresh_reads_again() {
    local!(async {
        let mut running = start();
        let date = spec("date +%N");
        running.mailbox.demand(asking(&[&date]));
        let first = until(&mut running.snapshot, |snapshot| {
            text(snapshot, &date).is_some_and(|text| !text.is_empty())
        })
        .await;

        running.mailbox.act(Refresh {
            source: spec("unknown"),
        });
        running.mailbox.act(Refresh {
            source: date.clone(),
        });
        let second = until(&mut running.snapshot, |snapshot| {
            text(snapshot, &date) != text(&first, &date)
        })
        .await;
        assert_ne!(text(&first, &date), text(&second, &date));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_missing_command_is_not_run_again_until_refreshed() {
    local!(async {
        let dir = tempdir().unwrap();
        let runs = dir.path().join("runs");
        let mut running = start();
        // a shell finds no program of this name: exit 127
        let missing = spec(&format!(
            "echo run >> {}; atria-no-such-command",
            runs.display()
        ));
        running.mailbox.demand(asking(&[&missing]));
        timeout(Duration::from_secs(10), async {
            while !fs::read_to_string(&runs).is_ok_and(|runs| runs.lines().count() == 1) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // it waits for a refresh and doesn't poll: nothing changes by itself
        running.snapshot.borrow_and_update();
        assert!(
            timeout(QUIET, running.snapshot.changed()).await.is_err(),
            "retried without being asked"
        );
        assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
        running.mailbox.act(Refresh {
            source: missing.clone(),
        });
        timeout(Duration::from_secs(10), async {
            while fs::read_to_string(&runs).unwrap().lines().count() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_missing_file_has_no_value_until_it_appears() {
    local!(async {
        let dir = tempdir().unwrap();
        let path = dir.path().join("value");
        let mut running = start();
        let source = file(&path);
        running.mailbox.demand(asking(&[&source]));
        tried(&running).await;
        assert_eq!(answer(&running.snapshot.borrow(), &source), None);

        fs::write(&path, " 7 \n").unwrap();
        let snapshot = until(&mut running.snapshot, |snapshot| works(snapshot, &source)).await;
        assert_eq!(text(&snapshot, &source).as_deref(), Some("7"));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_file_in_a_directory_that_isnt_there_waits_without_restarts_and_is_read_once_it_is() {
    local!(async {
        let dir = tempdir().unwrap();
        let path = dir.path().join("later/deeper/value");
        let mut running = start();
        let source = file(&path);
        running.mailbox.demand(asking(&[&source]));
        tried(&running).await;

        // no restart cycle: the answer stays as it is, and the service stays available
        running.snapshot.borrow_and_update();
        assert!(
            timeout(Duration::from_secs(2), running.snapshot.changed())
                .await
                .is_err(),
            "the source changed with nothing to read"
        );
        assert_eq!(
            *running.availability.borrow(),
            atria_core::Availability::Available
        );

        fs::create_dir_all(path.parent().unwrap()).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        fs::write(&path, "up\n").unwrap();
        let snapshot = until(&mut running.snapshot, |snapshot| works(snapshot, &source)).await;
        assert_eq!(text(&snapshot, &source).as_deref(), Some("up"));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_watched_file_is_read_again_when_it_changes() {
    local!(async {
        let dir = tempdir().unwrap();
        let path = dir.path().join("value");
        fs::write(&path, "1\n").unwrap();
        let mut running = start();
        let watched = Spec {
            watch: true,
            ..file(&path)
        };
        running.mailbox.demand(asking(&[&watched]));
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &watched).as_deref() == Some("1")
        })
        .await;
        // a replace by rename, as an editor saves
        let replacement = dir.path().join("value.tmp");
        fs::write(&replacement, "2\n").unwrap();
        fs::rename(&replacement, &path).unwrap();
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &watched).as_deref() == Some("2")
        })
        .await;
        fs::write(&path, "3\n").unwrap();
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &watched).as_deref() == Some("3")
        })
        .await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn an_interval_reads_again_at_its_multiples() {
    local!(async {
        let dir = tempdir().unwrap();
        let runs = dir.path().join("runs");
        let mut running = start();
        let ticking = Spec {
            interval: Interval(Duration::from_millis(250)),
            ..spec(&format!(
                "echo run >> {}; wc -l < {}",
                runs.display(),
                runs.display()
            ))
        };
        running.mailbox.demand(asking(&[&ticking]));
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &ticking).is_some_and(|text| text.parse::<u32>().is_ok_and(|n| n >= 3))
        })
        .await;
        running.mailbox.demand(asking(&[]));
        running.settled().await;
        let ran = fs::read_to_string(&runs).unwrap().lines().count();
        tokio::time::sleep(QUIET).await;
        assert!(
            fs::read_to_string(&runs).unwrap().lines().count() <= ran + 1,
            "it ran on after its last ask"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_failed_read_is_tried_again_after_the_backoff() {
    if rustix::process::getuid().is_root() {
        return;
    }
    local!(async {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secret");
        fs::write(&path, "open\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let mut running = start();
        let source = file(&path);
        running.mailbox.demand(asking(&[&source]));
        tried(&running).await;
        assert_eq!(answer(&running.snapshot.borrow(), &source), None);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let snapshot = until(&mut running.snapshot, |snapshot| works(snapshot, &source)).await;
        assert_eq!(text(&snapshot, &source).as_deref(), Some("open"));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn stopping_a_followed_source_ends_its_process_and_its_children() {
    local!(async {
        let dir = tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let mut running = start();
        let source = following(&format!(
            "sleep 60 & echo $! > {}; echo up; wait",
            pidfile.display()
        ));
        running.mailbox.demand(asking(&[&source]));
        until(&mut running.snapshot, |snapshot| {
            text(snapshot, &source).as_deref() == Some("up")
        })
        .await;
        let pid = fs::read_to_string(&pidfile).unwrap();
        assert!(alive(&pid));

        timeout(Duration::from_secs(5), running.shutdown())
            .await
            .unwrap();
        assert!(gone(&pid).await, "the child outlived the source");
    });
}

#[test]
fn a_named_pipe_is_refused_and_takes_no_thread_of_the_blocking_pool() {
    // one blocking thread: a read that waits for a writer would hold it for good
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(LocalSet::new().run_until(async {
        let dir = tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &pipe,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o644),
            0,
        )
        .unwrap();
        let running = start();
        let source = file(&pipe);
        running.mailbox.demand(asking(&[&source]));
        tried(&running).await;
        assert_eq!(answer(&running.snapshot.borrow(), &source), None);
        let job = timeout(Duration::from_secs(5), atria_core::spawn_blocking(|| 7)).await;
        assert_eq!(job.unwrap().unwrap(), 7, "the pool is held");
        running.shutdown().await;
    }));
}
