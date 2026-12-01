//! What a run says at the end: the counts, the slow tests, the ones that were flaky.

use serde::Serialize;

use crate::sched::{Attempt, Verdict, run_verdict, test_verdict};

#[derive(Debug, Serialize)]
pub struct RunReport {
    pub verdict: Verdict,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Serialize)]
pub struct TestReport {
    pub suite: String,
    pub name: String,
    pub verdict: Verdict,
    /// All attempts together.
    pub secs: f64,
    pub runs: Vec<RunReport>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub sessions: usize,
    pub compositor: String,
    pub repeat: usize,
    pub load: usize,
    pub build_secs: f64,
    /// From the sessions starting to the last test ending.
    pub wall_secs: f64,
    pub passed: usize,
    pub flaky: usize,
    pub failed: usize,
    pub not_run: usize,
    /// Why the run stopped before its end, if it did.
    pub stopped: Option<String>,
    pub tests: Vec<TestReport>,
}

impl Report {
    /// `attempts` is `[test][run]`, as the scheduler keeps it, for the `tests` named `(suite, name)`.
    pub fn new(tests: &[(String, String)], attempts: &[Vec<Vec<Attempt>>], retry: bool) -> Self {
        let tests: Vec<TestReport> = tests
            .iter()
            .zip(attempts)
            .map(|((suite, name), runs)| TestReport {
                suite: suite.clone(),
                name: name.clone(),
                verdict: test_verdict(runs, retry),
                secs: runs.iter().flatten().map(|attempt| attempt.secs).sum(),
                runs: runs
                    .iter()
                    .map(|attempts| RunReport {
                        verdict: run_verdict(attempts, retry),
                        attempts: attempts.clone(),
                    })
                    .collect(),
            })
            .collect();
        let count = |wanted| tests.iter().filter(|test| test.verdict == wanted).count();
        Self {
            sessions: 0,
            compositor: String::new(),
            repeat: attempts.first().map_or(0, Vec::len),
            load: 0,
            build_secs: 0.0,
            wall_secs: 0.0,
            passed: count(Verdict::Passed),
            flaky: count(Verdict::Flaky),
            failed: count(Verdict::Failed),
            not_run: count(Verdict::NotRun),
            stopped: None,
            tests,
        }
    }

    /// The run's exit status: nothing failed or went unrun, and with `strict` nothing was flaky.
    pub fn success(&self, strict: bool) -> bool {
        self.failed == 0 && self.not_run == 0 && !(strict && self.flaky > 0)
    }

    /// The text of the report.
    pub fn text(&self) -> String {
        let mut text = String::new();
        line(
            &mut text,
            &format!(
                "{} tests ({} runs each) in {:.1} s on {} {} sessions{}: {} passed, {} flaky, {} failed, {} not run",
                self.tests.len(),
                self.repeat,
                self.wall_secs,
                self.sessions,
                self.compositor,
                if self.load > 0 {
                    format!(" under {} busy loops", self.load)
                } else {
                    String::new()
                },
                self.passed,
                self.flaky,
                self.failed,
                self.not_run
            ),
        );
        if let Some(why) = &self.stopped {
            line(&mut text, &format!("stopped early: {why}"));
        }
        for (title, wanted) in [
            (
                "flaky (failed, then passed on the retry; not counted as passed)",
                Verdict::Flaky,
            ),
            ("failed", Verdict::Failed),
            ("not run", Verdict::NotRun),
        ] {
            let listed: Vec<&TestReport> = self
                .tests
                .iter()
                .filter(|test| test.verdict == wanted)
                .collect();
            if listed.is_empty() {
                continue;
            }
            line(&mut text, &format!("{title}:"));
            for test in listed {
                let failed_runs = test
                    .runs
                    .iter()
                    .filter(|run| run.attempts.iter().any(|attempt| !attempt.ok))
                    .count();
                line(
                    &mut text,
                    &format!(
                        "  {}::{} ({failed_runs} of {} runs had a failure)",
                        test.suite,
                        test.name,
                        test.runs.len()
                    ),
                );
                failed_attempts(&mut text, test);
            }
        }
        let alone: usize = self
            .tests
            .iter()
            .filter(|test| {
                test.runs
                    .iter()
                    .flat_map(|run| &run.attempts)
                    .any(|attempt| attempt.alone)
            })
            .count();
        if alone > 0 {
            line(
                &mut text,
                &format!(
                    "{alone} tests ran alone after the pool (a timing budget missed under its load)"
                ),
            );
        }
        let mut slowest: Vec<&TestReport> = self.tests.iter().collect();
        slowest.sort_by(|a, b| b.secs.total_cmp(&a.secs));
        line(&mut text, "slowest:");
        for test in slowest.into_iter().take(10) {
            line(
                &mut text,
                &format!("  {:6.1} s  {}::{}", test.secs, test.suite, test.name),
            );
        }
        text
    }
}

/// One line per failed attempt of `test`: its panic line and where its evidence is.
fn failed_attempts(out: &mut String, test: &TestReport) {
    for attempt in test.runs.iter().flat_map(|run| &run.attempts) {
        if !attempt.ok {
            line(
                out,
                &format!(
                    "    {}::{}: {}  [{}]",
                    test.suite,
                    test.name,
                    attempt.note.as_deref().unwrap_or("failed"),
                    attempt.evidence.as_deref().unwrap_or("no evidence"),
                ),
            );
        }
    }
}

fn line(text: &mut String, line: &str) {
    text.push_str(line);
    text.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(ok: bool, secs: f64) -> Attempt {
        Attempt {
            ok,
            budget: false,
            alone: false,
            secs,
            session: "s".to_owned(),
            note: None,
            evidence: None,
        }
    }

    fn named(count: usize) -> Vec<(String, String)> {
        (0..count)
            .map(|i| ("a:b".to_owned(), format!("t{i}")))
            .collect()
    }

    #[test]
    fn the_counts_keep_flaky_apart_from_passed() {
        let attempts = vec![
            vec![vec![attempt(true, 1.0)]],
            vec![vec![attempt(false, 2.0), attempt(true, 3.0)]],
            vec![vec![attempt(false, 1.0), attempt(false, 1.0)]],
            vec![vec![]],
        ];
        let report = Report::new(&named(4), &attempts, true);
        assert_eq!(
            (report.passed, report.flaky, report.failed, report.not_run),
            (1, 1, 1, 1)
        );
        assert!(!report.success(false));
        assert_eq!(report.tests[1].secs, 5.0);
        let text = report.text();
        assert!(text.contains("a:b::t1"), "{text}");
        assert!(text.contains("not counted as passed"), "{text}");
    }

    #[test]
    fn each_failed_attempt_names_its_panic_and_evidence() {
        let failed = |note: &str, dir: &str| Attempt {
            note: Some(note.to_owned()),
            evidence: Some(dir.to_owned()),
            ..attempt(false, 1.0)
        };
        let attempts = vec![
            vec![vec![
                failed("panicked at x.rs:1: boom", "/ev/a/attempt-0"),
                failed("panicked at x.rs:1: boom", "/ev/a/attempt-1"),
            ]],
            vec![vec![
                failed("timed out after 180 s", "/ev/b/attempt-2"),
                attempt(true, 1.0),
            ]],
        ];
        let report = Report::new(&named(2), &attempts, true);
        let text = report.text();
        assert!(
            text.contains("    a:b::t0: panicked at x.rs:1: boom  [/ev/a/attempt-0]\n"),
            "{text}"
        );
        assert!(text.contains("[/ev/a/attempt-1]"), "{text}");
        assert!(
            text.contains("    a:b::t1: timed out after 180 s  [/ev/b/attempt-2]\n"),
            "{text}"
        );
        assert!(!text.contains("a:b::t1: failed"), "{text}");
        let json = serde_json::to_value(&report).expect("json");
        let first = &json["tests"][0]["runs"][0]["attempts"][0];
        assert_eq!(first["note"], "panicked at x.rs:1: boom");
        assert_eq!(first["evidence"], "/ev/a/attempt-0");
        let passed = &json["tests"][1]["runs"][0]["attempts"][1];
        assert!(passed.get("note").is_none() && passed.get("evidence").is_none());
    }

    #[test]
    fn flaky_fails_a_strict_run_only() {
        let attempts = vec![vec![vec![attempt(false, 1.0), attempt(true, 1.0)]]];
        let report = Report::new(&named(1), &attempts, true);
        assert!(report.success(false));
        assert!(!report.success(true));
    }

    #[test]
    fn the_slowest_ten_come_first() {
        let attempts: Vec<_> = (0..12)
            .map(|i| vec![vec![attempt(true, f64::from(i))]])
            .collect();
        let text = Report::new(&named(12), &attempts, true).text();
        let slowest: Vec<&str> = text
            .lines()
            .skip_while(|line| *line != "slowest:")
            .skip(1)
            .collect();
        assert_eq!(slowest.len(), 10);
        assert!(slowest[0].ends_with("t11"), "{slowest:?}");
        assert!(slowest[9].ends_with("t2"), "{slowest:?}");
    }
}
