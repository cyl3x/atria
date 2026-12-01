//! The [`Calculator`] service: a helper process that evaluates what the config asks, kept only
//! while a counting window asks, and killed when an evaluation takes too long.

use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;

use atria_core::actor::{Ctx, Failure, Needs, ProcessEvent, Service, Surface, Work};
use atria_core::{Process, ProcessError, error_chain, spawn_blocking_as};
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::runtime::Handle;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::helper::{Refusal, Reply, Request};
use crate::view::{
    self, CalculatorFailureReason, CalculatorResult, CalculatorState, CalculatorView,
};
use crate::{Backends, Error};

const STOPPED: &str = "the calculator stopped";
const TIMED_OUT: &str = "took too long";

/// A running helper.
struct Helper {
    stdin: ChildStdin,
    /// Whether numbat's prelude is loaded: until then it can't be timed.
    ready: bool,
}

/// An expression the helper is evaluating.
struct Job {
    id: u64,
    expression: String,
    /// When it is too late; set once the helper is ready and has the expression.
    deadline: Option<Instant>,
}

/// The live expressions, which may be anything the user typed: only their number shows.
#[derive(Clone, PartialEq, Eq)]
struct Live(Vec<String>);

impl fmt::Debug for Live {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} expressions", self.0.len())
    }
}

/// The calculator service.
///
/// Nothing runs while no counting window's binding asks about an expression. Then a helper
/// process (`atria calculate`) loads numbat and takes one expression at a time; the expressions
/// that have no answer wait their turn, and one that leaves the live set before its turn is never
/// evaluated. An evaluation that outlasts the time limit kills the helper and fails its
/// expression `timed-out`; a helper that ends on its own fails it `unavailable`. The next
/// expression gets a new helper. The run fails only when the helper can't be started or ends
/// before it is ready.
#[derive(Debug)]
pub struct Calculator {
    backends: Backends,
    /// Names the helper's process: a new one is a new helper, and what an old one says is moot.
    generation: u64,
    helper: Option<Helper>,
    job: Option<Job>,
    /// The live expressions that wait for the helper, in the order they were asked.
    queued: VecDeque<String>,
    next_id: u64,
}

impl fmt::Debug for Helper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Helper")
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

/// Reads the helper's metadata on the blocking pool, counted as the calculator's.
async fn program_metadata(program: PathBuf) -> std::io::Result<std::fs::Metadata> {
    spawn_blocking_as(&Handle::current(), "calculator-program", move || {
        std::fs::metadata(&program)
    })
    .await
    .map_err(std::io::Error::other)?
}

fn failed(reason: CalculatorFailureReason, detail: &str) -> Reply {
    Reply {
        failure: Some(Refusal::new(reason, detail)),
        ..Reply::default()
    }
}

impl Service for Calculator {
    const NAME: &'static str = "calculator";
    const QUEUE: usize = 64;
    type Config = Backends;
    type State = CalculatorState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<CalculatorView>()
            .failure::<CalculatorFailureReason>()
            .query::<view::Result>();
    }

    async fn start(backends: &Backends, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        // a bare name is looked up in PATH when the helper starts
        if backends.program.components().count() > 1
            && let Err(source) = program_metadata(backends.program.clone()).await
        {
            return Err(Error::Start(ProcessError::Start {
                command: backends.program.to_string_lossy().into_owned(),
                source,
            }));
        }
        ctx.publish(CalculatorState);
        Ok(Self {
            backends: backends.clone(),
            generation: 0,
            helper: None,
            job: None,
            queued: VecDeque::new(),
            next_id: 0,
        })
    }

    /// While an expression is live, the helper process and the live set; the deadline while an
    /// expression is running. Nothing at rest.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        let live: Vec<String> = needs
            .queries::<view::Result>()
            .map(|asked| asked.expression.clone())
            .collect();
        if live.is_empty() {
            return work;
        }
        work.hold_with("live", Live(live), Self::live_changed, Self::unlive);
        work.process(
            "helper",
            self.generation,
            Process::program(&self.backends.program, &self.backends.arguments).keep_stdin(),
            Self::helper_event,
        );
        work.at(
            "deadline",
            self.job.as_ref().and_then(|job| job.deadline),
            Self::too_late,
        );
        work
    }
}

impl Calculator {
    /// The live set changed: forgets the queue and queues the live expressions that have no
    /// answer and aren't running. Their old answers stay while they are live.
    async fn live_changed(&mut self, live: &Live, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let running = self.job.as_ref().map(|job| job.expression.as_str());
        self.queued = live
            .0
            .iter()
            .filter(|expression| {
                Some(expression.as_str()) != running && {
                    let asked = view::Result {
                        expression: (*expression).clone(),
                    };
                    ctx.answer_of(&asked).is_none()
                        && ctx
                            .failure_of::<_, CalculatorFailureReason>(&asked)
                            .is_none()
                }
            })
            .cloned()
            .collect();
        self.pump(ctx).await
    }

    /// Nothing is asked about any more: the helper goes with the item, and what it was doing
    /// with it.
    fn unlive(&mut self, _ctx: &mut Ctx<Self>) {
        self.restart();
        self.job = None;
        self.queued.clear();
    }

    /// What the helper process does: starts, prints a line, or ends.
    async fn helper_event(
        &mut self,
        generation: &u64,
        event: ProcessEvent,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        if *generation != self.generation {
            return Ok(());
        }
        match event {
            ProcessEvent::Started(stdin) => {
                let Some(stdin) = stdin else {
                    return Err(Error::Start(ProcessError::Start {
                        command: self.backends.program.to_string_lossy().into_owned(),
                        source: std::io::Error::other("no stdin"),
                    }));
                };
                self.helper = Some(Helper {
                    stdin,
                    ready: false,
                });
                self.pump(ctx).await
            }
            ProcessEvent::Line(line) => self.heard(&line, ctx).await,
            ProcessEvent::Ended(error) => {
                let was_ready = self.helper.as_ref().is_some_and(|helper| helper.ready);
                // the text of a helper's stderr may hold the expression
                if let ProcessError::Exited { status, .. } = error {
                    warn!(global = "Calculator", %status, "the helper ended");
                } else {
                    warn!(global = "Calculator", "the helper's output failed");
                }
                self.ended(ctx);
                // a helper that never got ready would be started again at once: the run ends, and
                // the service's recovery paces the next one
                if was_ready {
                    Ok(())
                } else {
                    Err(Error::Start(error))
                }
            }
        }
    }

    /// Takes a line the helper printed.
    async fn heard(&mut self, line: &str, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Ok(reply) = serde_json::from_str::<Reply>(line) else {
            warn!(
                global = "Calculator",
                "the helper printed a line that isn't an answer"
            );
            return Ok(());
        };
        if reply.ready {
            if let Some(failure) = &reply.failure {
                warn!(
                    global = "Calculator",
                    detail = %failure.detail,
                    "numbat's prelude didn't load: units and most functions are missing"
                );
            }
            if let Some(helper) = self.helper.as_mut() {
                helper.ready = true;
            }
            let limit = self.backends.time_limit;
            if let Some(job) = self.job.as_mut() {
                job.deadline = Some(Instant::now() + limit);
            }
            return Ok(());
        }
        if self.job.as_ref().is_some_and(|job| job.id == reply.id)
            && let Some(job) = self.job.take()
        {
            Self::answer(ctx, job.expression, reply);
        }
        self.pump(ctx).await
    }

    /// The evaluation outlasted its limit: the helper is killed by a new one taking its place,
    /// which loads while the next expression waits.
    fn too_late(&mut self, ctx: &mut Ctx<Self>) {
        debug!(global = "Calculator", "an evaluation took too long");
        self.restart();
        if let Some(job) = self.job.take() {
            Self::answer(
                ctx,
                job.expression,
                failed(CalculatorFailureReason::TimedOut, TIMED_OUT),
            );
        }
    }

    /// The helper is gone: its expression is answered as lost.
    fn ended(&mut self, ctx: &mut Ctx<Self>) {
        self.restart();
        if let Some(job) = self.job.take() {
            Self::answer(
                ctx,
                job.expression,
                failed(CalculatorFailureReason::Unavailable, STOPPED),
            );
        }
    }

    /// Drops the helper: the next process, under a new name, starts at once while expressions
    /// are live, and the old one is stopped with its item.
    fn restart(&mut self) {
        self.helper = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Sends the first waiting expression when the helper is free. An empty one is answered at
    /// once; the others wait until the helper has started.
    async fn pump(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        while self.job.is_none() {
            let Some(next) = self.queued.front() else {
                break;
            };
            if next.trim().is_empty() {
                if let Some(expression) = self.queued.pop_front() {
                    Self::answer(ctx, expression, Reply::default());
                }
                continue;
            }
            let Some(helper) = self.helper.as_mut() else {
                break;
            };
            let Some(expression) = self.queued.pop_front() else {
                break;
            };
            self.next_id = self.next_id.wrapping_add(1);
            let id = self.next_id;
            let request = Request {
                id,
                expression: expression.clone(),
            };
            let mut line = serde_json::to_string(&request).unwrap_or_default();
            line.push('\n');
            let sent = helper.stdin.write_all(line.as_bytes()).await;
            let deadline = helper
                .ready
                .then(|| Instant::now() + self.backends.time_limit);
            self.job = Some(Job {
                id,
                expression,
                deadline,
            });
            if let Err(error) = sent {
                debug!(global = "Calculator", error = %error_chain(&error), "the helper doesn't read its input");
                self.ended(ctx);
            }
        }
        Ok(())
    }

    /// Answers `expression`, or fails its query; one nobody asks about any more is of no use,
    /// and the context drops it.
    fn answer(ctx: &mut Ctx<Self>, expression: String, reply: Reply) {
        let asked = view::Result { expression };
        match reply.failure {
            Some(refusal) => ctx.fail(&asked, Failure::new(refusal.reason, refusal.detail)),
            None => ctx.answer(&asked, CalculatorResult { value: reply.value }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use atria_core::definition::{AnyQuery, Demanded, Service as _, Value, check_generated};

    use super::*;

    fn needs(expressions: &[&str]) -> Needs<Calculator> {
        expressions
            .iter()
            .fold(Needs::default(), |needs, expression| {
                needs.query(view::Result {
                    expression: (*expression).to_owned(),
                })
            })
    }

    fn backends() -> Backends {
        Backends {
            program: "sh".into(),
            arguments: Vec::new(),
            time_limit: Duration::from_millis(500),
        }
    }

    async fn started() -> (Calculator, Ctx<Calculator>) {
        let mut ctx = Ctx::detached();
        let calculator = Calculator::start(&backends(), &mut ctx).await.unwrap();
        (calculator, ctx)
    }

    /// A process that reads and ignores its stdin, and that stdin; it ends with the process.
    fn reader() -> (tokio::process::Child, ChildStdin) {
        let mut cat = tokio::process::Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = cat.stdin.take().unwrap();
        (cat, stdin)
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Calculator::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_call_of_result_is_an_ask_for_its_expression() {
        let definition = Calculator::definition();
        let mut demanded = Demanded::default();
        demanded.call("Calculator", "result", vec![Value::from("3 ft to cm")], 1.0);
        let made = definition.demand(&demanded, &mut |_| {});
        assert_eq!(made.queries.len(), 1);
        assert_eq!(
            made.queries.first().and_then(AnyQuery::get::<view::Result>),
            Some(&view::Result {
                expression: "3 ft to cm".to_owned()
            })
        );
    }

    #[test]
    fn the_result_has_an_attempt_and_no_pending_flag() {
        let definition = Calculator::definition();
        let result = &definition.globals[0].queries[0];
        assert_eq!(result.attempt, Some("result-attempt"));
        assert_eq!(
            result.pending_value().field("value"),
            Some(&Value::from(""))
        );
        assert!(result.pending_value().field("pending").is_none());
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs_and_state() {
        let (mut calculator, _ctx) = started().await;
        assert_eq!(
            calculator.work(&Needs::default()).described(),
            Vec::<String>::new(),
            "nothing runs at rest"
        );
        assert_eq!(
            calculator.work(&needs(&["1 + 1"])).described(),
            ["live[()](held, 1 expressions)", "helper[0](process)"]
        );
        calculator.job = Some(Job {
            id: 1,
            expression: "1 + 1".to_owned(),
            deadline: None,
        });
        assert_eq!(
            calculator.work(&needs(&["1 + 1"])).described().len(),
            2,
            "no deadline until the helper is ready"
        );
        calculator.job = Some(Job {
            id: 1,
            expression: "1 + 1".to_owned(),
            deadline: Some(Instant::now() + Duration::from_secs(1)),
        });
        assert_eq!(calculator.work(&needs(&["1 + 1"])).described().len(), 3);
        calculator.restart();
        assert_eq!(
            calculator.work(&needs(&["1 + 1"])).described().get(1),
            Some(&"helper[1](process)".to_owned()),
            "a new helper is a new key"
        );
    }

    #[tokio::test]
    async fn handlers_are_methods_that_answer_through_the_ctx() {
        let (mut calculator, mut ctx) = started().await;
        ctx.set_needs(&needs(&["", "2 + 2"]));
        let live = Live(vec![String::new(), "2 + 2".to_owned()]);
        calculator.live_changed(&live, &mut ctx).await.unwrap();
        let blank = view::Result {
            expression: String::new(),
        };
        let pending = view::Result {
            expression: "2 + 2".to_owned(),
        };
        assert!(
            ctx.answer_of(&blank).is_some(),
            "an empty expression answers at once"
        );
        assert!(
            ctx.answer_of(&pending).is_none(),
            "an expression waits for the helper"
        );
        assert!(calculator.job.is_none());

        let (_cat1, stdin1) = reader();
        calculator
            .helper_event(&0, ProcessEvent::Started(Some(stdin1)), &mut ctx)
            .await
            .unwrap();
        assert_eq!(calculator.job.as_ref().map(|job| job.id), Some(1));
        assert!(
            calculator
                .job
                .as_ref()
                .is_some_and(|job| job.deadline.is_none()),
            "the helper isn't ready, so nothing is timed"
        );

        calculator
            .helper_event(
                &0,
                ProcessEvent::Line(r#"{"ready":true}"#.to_owned()),
                &mut ctx,
            )
            .await
            .unwrap();
        assert!(
            calculator
                .job
                .as_ref()
                .is_some_and(|job| job.deadline.is_some())
        );

        // only the current helper's lines count
        calculator
            .helper_event(
                &7,
                ProcessEvent::Line(r#"{"id":1,"value":"4"}"#.to_owned()),
                &mut ctx,
            )
            .await
            .unwrap();
        assert!(ctx.answer_of(&pending).is_none());

        calculator
            .helper_event(
                &0,
                ProcessEvent::Line(r#"{"id":1,"value":"4"}"#.to_owned()),
                &mut ctx,
            )
            .await
            .unwrap();
        assert_eq!(
            ctx.answer_of(&pending)
                .and_then(|answer| answer.value.as_deref()),
            Some("4")
        );
        assert!(calculator.job.is_none());
    }

    #[tokio::test]
    async fn a_deadline_answers_timed_out_and_a_lost_helper_answers_stopped() {
        let (mut calculator, mut ctx) = started().await;
        ctx.set_needs(&needs(&["slow", "lost"]));
        let live = Live(vec!["slow".to_owned(), "lost".to_owned()]);
        calculator.live_changed(&live, &mut ctx).await.unwrap();
        let (_cat2, stdin2) = reader();
        calculator
            .helper_event(&0, ProcessEvent::Started(Some(stdin2)), &mut ctx)
            .await
            .unwrap();

        calculator.too_late(&mut ctx);
        let reason = |ctx: &Ctx<Calculator>, expression: &str| {
            ctx.failure_of::<_, CalculatorFailureReason>(&view::Result {
                expression: expression.to_owned(),
            })
            .map(|failure| failure.reason)
        };
        assert_eq!(
            reason(&ctx, "slow"),
            Some(CalculatorFailureReason::TimedOut)
        );
        assert_eq!(calculator.generation, 1, "the helper is replaced");

        let (_cat3, stdin3) = reader();
        calculator
            .helper_event(&1, ProcessEvent::Started(Some(stdin3)), &mut ctx)
            .await
            .unwrap();
        calculator.ended(&mut ctx);
        assert_eq!(
            reason(&ctx, "lost"),
            Some(CalculatorFailureReason::Unavailable)
        );
        assert!(calculator.helper.is_none());
    }

    #[tokio::test]
    async fn nothing_asked_means_no_helper_and_no_queue() {
        let (mut calculator, mut ctx) = started().await;
        ctx.set_needs(&needs(&["x"]));
        calculator
            .live_changed(&Live(vec!["x".to_owned()]), &mut ctx)
            .await
            .unwrap();
        let (_cat4, stdin4) = reader();
        calculator
            .helper_event(&0, ProcessEvent::Started(Some(stdin4)), &mut ctx)
            .await
            .unwrap();
        calculator.unlive(&mut ctx);
        assert!(calculator.helper.is_none() && calculator.job.is_none());
        assert!(calculator.queued.is_empty());
    }
}
