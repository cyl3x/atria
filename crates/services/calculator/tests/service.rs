//! The service on the actor runtime against helpers in a temporary directory: the real one (the
//! test binary `calculator-helper`) for what numbat answers, and `sh` scripts that play a helper
//! for what the service does with a helper that is slow, crashes or is stopped. Nothing of the
//! machine's is touched, and nothing reaches the network. Each test runs on a `LocalSet`, where
//! actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::assert_matches;
use std::fs;
use std::path::Path;
use std::time::Duration;

use atria_calculator::{Backends, Calculator, CalculatorResult, Result as Asking};
use atria_core::actor::Demand;
use atria_core::definition::AnyQuery;
use atria_core::{Availability, UnavailableReason};
use atria_test_support::{Running, until};
use tokio::task::LocalSet;

fn real(time_limit: Duration) -> Running<Calculator> {
    Running::start(Backends {
        program: env!("CARGO_BIN_EXE_calculator-helper").into(),
        arguments: Vec::new(),
        time_limit,
    })
}

/// A helper that is a shell script: it gets the temporary directory as `$1`, says `ready`, and
/// answers each request with the value `ok` after running `body`, which sees the `$line`.
fn script(directory: &Path, body: &str, time_limit: Duration) -> Running<Calculator> {
    let script = format!(
        "echo '{{\"ready\":true}}'\n\
         while IFS= read -r line; do\n\
         {body}\n\
         id=${{line#*:}}; id=${{id%%,*}}\n\
         echo \"{{\\\"id\\\":$id,\\\"value\\\":\\\"ok\\\"}}\"\n\
         done"
    );
    Running::start(Backends {
        program: "sh".into(),
        arguments: vec![
            "-c".into(),
            script.into(),
            "sh".into(),
            directory.as_os_str().to_owned(),
        ],
        time_limit,
    })
}

fn asking(expression: &str) -> Asking {
    Asking {
        expression: expression.to_owned(),
    }
}

/// Asks about `expressions`: the live set as the windows' bindings give it.
fn live(running: &Running<Calculator>, expressions: &[&str]) {
    running.mailbox.demand(
        expressions
            .iter()
            .fold(Demand::default(), |demand, expression| {
                demand.query(asking(expression))
            }),
    );
}

/// How an expression ended: its value, or why it has none.
#[derive(Debug, Default)]
struct Solved {
    value: Option<String>,
    failure: Option<(String, String)>,
}

/// The outcome of `expression`, once the snapshot holds an answer or a failure for it.
async fn answer(running: &mut Running<Calculator>, expression: &str) -> Solved {
    let query = asking(expression);
    until(&mut running.snapshot, |snapshot| {
        snapshot.answer_of(&query).is_some()
            || snapshot
                .query_failures
                .contains_key(&AnyQuery::new(query.clone()))
    })
    .await;
    let snapshot = running.snapshot.borrow();
    Solved {
        value: snapshot
            .answer_of(&query)
            .and_then(|answer: &CalculatorResult| answer.value.clone()),
        failure: snapshot
            .query_failures
            .get(&AnyQuery::new(query.clone()))
            .map(|failed| (failed.reason.to_string(), failed.detail.clone())),
    }
}

/// The expressions that have an answer, in no particular order.
fn answered(running: &Running<Calculator>, of: &[&str]) -> Vec<String> {
    let snapshot = running.snapshot.borrow();
    of.iter()
        .filter(|expression| snapshot.answer_of(&asking(expression)).is_some())
        .map(|expression| (*expression).to_owned())
        .collect()
}

fn kind(solved: &Solved) -> Option<&str> {
    solved.failure.as_ref().map(|(reason, _)| reason.as_str())
}

fn value(solved: &Solved) -> Option<&str> {
    solved.value.as_deref()
}

/// Runs a test body on a `LocalSet`, where the actor runs.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

#[tokio::test]
async fn the_real_helper_converts_units_and_says_what_went_wrong() {
    local!(async {
        let mut running = real(Duration::from_secs(30));
        running.until_available().await;

        live(&running, &["3 ft to cm"]);
        let solved = answer(&mut running, "3 ft to cm").await;
        assert_eq!(value(&solved), Some("91.44 cm"));
        assert_eq!(solved.failure, None);

        live(&running, &["1 / 0"]);
        let solved = answer(&mut running, "1 / 0").await;
        assert_eq!(value(&solved), None);
        assert_eq!(kind(&solved), Some("invalid"));
        assert_eq!(
            solved.failure.map(|(_, detail)| detail).as_deref(),
            Some("Division by zero")
        );

        live(&running, &["let x = 5"]);
        let solved = answer(&mut running, "let x = 5").await;
        assert_eq!((solved.value, solved.failure), (None, None));

        live(&running, &["x"]);
        let solved = answer(&mut running, "x").await;
        assert!(
            solved.failure.is_some(),
            "a definition outlived its expression"
        );

        live(&running, &["  "]);
        let solved = answer(&mut running, "  ").await;
        assert_eq!((solved.value, solved.failure), (None, None));

        let long = "1".repeat(1001);
        live(&running, &[&long]);
        let solved = answer(&mut running, &long).await;
        assert_eq!(kind(&solved), Some("too-long"));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn expressions_that_never_end_are_answered_and_the_next_works() {
    local!(async {
        let mut running = real(Duration::from_millis(500));
        running.until_available().await;
        for expression in [
            "sum(range(1, 1e9))",
            "fn f(x: Scalar) -> Scalar = f(x)\nf(1)",
            "fn grow(x: Scalar) -> Scalar = 1 + grow(x + 1)\ngrow(1)",
        ] {
            live(&running, &[expression]);
            let solved = answer(&mut running, expression).await;
            // the time limit or the helper's memory limit, whichever came first
            assert_matches!(
                kind(&solved),
                Some("timed-out" | "unavailable"),
                "{expression}: {solved:?}"
            );
            live(&running, &["1 + 1"]);
            let solved = answer(&mut running, "1 + 1").await;
            assert_eq!(value(&solved), Some("2"), "after {expression}");
        }
        running.shutdown().await;
    });
}

#[tokio::test]
async fn an_expression_that_left_the_live_set_before_its_turn_is_never_evaluated() {
    local!(async {
        let directory = tempfile::tempdir().unwrap();
        let mut running = script(
            directory.path(),
            "echo \"$line\" >> \"$1/log\"; sleep 0.4",
            Duration::from_secs(30),
        );
        running.until_available().await;
        live(&running, &["a"]);
        // a is on its way to the helper, which then takes 0.4 s over it
        while !fs::read_to_string(directory.path().join("log")).is_ok_and(|log| log.contains('a')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        live(&running, &["b"]);
        live(&running, &["c"]);
        let solved = answer(&mut running, "c").await;
        assert_eq!(value(&solved), Some("ok"));
        let log = fs::read_to_string(directory.path().join("log")).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(log.contains("\"a\""), "{log}");
        assert!(log.contains("\"c\""), "{log}");
        assert!(!log.contains("\"b\""), "{log}");
        assert_eq!(
            answered(&running, &["a", "b", "c"]),
            ["c"],
            "the answer to a, which left the set while it ran, is dropped"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn every_live_expression_is_evaluated_once_and_answered() {
    local!(async {
        let directory = tempfile::tempdir().unwrap();
        let mut running = script(
            directory.path(),
            "echo \"$line\" >> \"$1/log\"",
            Duration::from_secs(30),
        );
        running.until_available().await;
        live(&running, &["a", "b"]);
        answer(&mut running, "a").await;
        answer(&mut running, "b").await;
        // a live set that keeps an expression doesn't evaluate it again
        live(&running, &["b", "c"]);
        answer(&mut running, "c").await;
        let log = fs::read_to_string(directory.path().join("log")).unwrap();
        assert_eq!(log.lines().count(), 3, "{log}");
        assert_eq!(
            answered(&running, &["a", "b", "c"]),
            ["b", "c"],
            "a is forgotten with its ask"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn an_evaluation_past_the_time_limit_kills_the_helper_and_the_next_gets_a_new_one() {
    local!(async {
        let directory = tempfile::tempdir().unwrap();
        let mut running = script(
            directory.path(),
            "if [ ! -e \"$1/hung\" ]; then touch \"$1/hung\"; echo $$ > \"$1/pid\"; sleep 30; fi",
            Duration::from_millis(300),
        );
        running.until_available().await;
        live(&running, &["slow"]);
        let solved = answer(&mut running, "slow").await;
        assert_eq!(kind(&solved), Some("timed-out"));
        assert_eq!(value(&solved), None);
        let hung = fs::read_to_string(directory.path().join("pid")).unwrap();
        let alive = || Path::new(&format!("/proc/{}", hung.trim())).exists();
        // the stop gives it half a second to end by itself, then kills its group
        for _ in 0..200 {
            if !alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!alive(), "the helper still runs");

        live(&running, &["fast"]);
        let solved = answer(&mut running, "fast").await;
        assert_eq!(value(&solved), Some("ok"));
        assert_eq!(solved.failure, None);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_helper_that_ends_is_answered_as_stopped_and_started_again() {
    local!(async {
        let directory = tempfile::tempdir().unwrap();
        let mut running = script(
            directory.path(),
            "if [ ! -e \"$1/crashed\" ]; then touch \"$1/crashed\"; exit 3; fi",
            Duration::from_secs(30),
        );
        running.until_available().await;
        live(&running, &["boom"]);
        let solved = answer(&mut running, "boom").await;
        assert_eq!(kind(&solved), Some("unavailable"));

        live(&running, &["again"]);
        let solved = answer(&mut running, "again").await;
        assert_eq!(value(&solved), Some("ok"));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_helper_that_ends_before_it_is_ready_ends_the_run_instead_of_starting_again_at_once() {
    local!(async {
        let mut running = Running::<Calculator>::start(Backends {
            program: "sh".into(),
            arguments: vec!["-c".into(), "exit 1".into()],
            time_limit: Duration::from_secs(30),
        });
        running.until_available().await;
        live(&running, &["boom"]);
        running.until_unavailable().await;
    });
}

#[tokio::test]
async fn the_helper_runs_only_while_an_expression_is_live() {
    local!(async {
        let directory = tempfile::tempdir().unwrap();
        let mut running = script(
            directory.path(),
            "echo \"$line\" >> \"$1/log\"",
            Duration::from_secs(30),
        );
        running.until_available().await;
        running.settled().await;
        // nothing live: nothing runs
        assert!(!directory.path().join("log").exists());

        live(&running, &["asked"]);
        answer(&mut running, "asked").await;
        let log = fs::read_to_string(directory.path().join("log")).unwrap();
        assert!(log.contains("asked"), "{log}");
        live(&running, &[]);
        until(&mut running.snapshot, |snapshot| {
            snapshot.answer_of(&asking("asked")).is_none()
        })
        .await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_helper_that_isnt_asked_anymore_is_gone() {
    local!(async {
        let directory = tempfile::tempdir().unwrap();
        let mut running = script(
            directory.path(),
            "echo $$ > \"$1/pid\"",
            Duration::from_secs(30),
        );
        running.until_available().await;
        live(&running, &["x"]);
        answer(&mut running, "x").await;
        let pid = fs::read_to_string(directory.path().join("pid")).unwrap();
        let alive = || Path::new(&format!("/proc/{}", pid.trim())).exists();
        assert!(alive());

        live(&running, &[]);
        for _ in 0..200 {
            if !alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!alive(), "the helper outlived its demand");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_helper_that_isnt_there_makes_it_unavailable() {
    local!(async {
        let mut running = Running::<Calculator>::start(Backends {
            program: "/nonexistent/atria".into(),
            arguments: vec!["calculate".into()],
            time_limit: Duration::from_millis(500),
        });
        let availability = running.until_unavailable().await;
        assert_matches!(
            availability,
            Availability::Unavailable {
                reason: UnavailableReason::NotRunning,
                ..
            }
        );
    });
}
