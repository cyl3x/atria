//! The program of a script global, as an actor: it runs the program the config declares, merges
//! the JSON lines it prints into its state, and writes what the windows want and ask of the
//! global, and the global's calls, as lines to it.
//!
//! - **Out:** every line the program prints is a JSON object; its keys merge into the
//!   [`ScriptState`], a key replacing its earlier value. A line with exactly the keys `answer` and
//!   `value` is the answer to an ask (below), not state.
//! - **In:** `{"reads":{…}}`, `{"call":"name","args":[…]}` and
//!   `{"ask":"name","args":[…],"id":n}`, one per line.
//!   - `reads` holds each property of the global that a counting window reads, as `null`, or as
//!     the shortest interval in milliseconds a window asks of it with `<property>-every`. It is
//!     sent when the program starts (unless nothing is read) and whenever it changes, before the
//!     `call` and `ask` lines of the same run.
//!   - An ask is a pure callback of the global that a counting window's binding calls: each live
//!     one is sent once, with an id, and the program answers with `{"answer":n,"value":…}`
//!     whenever it can. The answer is kept while the ask is live, and a program that restarts is
//!     asked the live asks again.
//!
//! With an interval of zero the program keeps running and reads its input on stdin. Otherwise it
//! runs at the multiples of the interval on the wall clock, or of the shortest interval asked of
//! a property when that is shorter, and at once for a call, for a changed `reads` line and for an
//! ask it wasn't asked; each run gets the `reads` line, every live ask and the calls since the
//! last run on stdin, which is then closed.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::Duration;

use atria_core::actor::{ActionType, Actor, Ctx, DemandOf, Handlers, ProcessEvent, Work};
use atria_core::{Counted, HelperKind, Output, Process, ProcessError, Recover, Recovery};
use serde_json::{Map, Value as Json, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// How many input lines wait for a program that doesn't read its stdin.
const WRITE_QUEUE: usize = 64;

/// How long one run of an interval program may take.
const RUN_LIMIT: Duration = Duration::from_secs(30);

type Object = Map<String, Json>;

/// A program as a config declares it for a global.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Spec {
    /// The global it fills, for the logs.
    pub(crate) global: &'static str,
    /// The program and its arguments, no shell (`["sh", "-c", "…"]` for one).
    pub(crate) command: Vec<String>,
    /// Zero keeps the program running and talks to it on stdin; otherwise it runs at each
    /// multiple of the interval on the wall clock, and when there is something new to tell it.
    pub(crate) interval: Duration,
}

/// What the program said so far: the latest value of every key it printed, and its answers to the
/// live asks.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ScriptState {
    /// The latest value of each key.
    pub(crate) values: Object,
    /// The answer to each live ask that the program gave.
    pub(crate) answers: HashMap<ScriptQuery, Json>,
    /// Whether the program has printed a JSON object line, `{}` included.
    pub(crate) printed: bool,
}

/// The properties of the global the counting windows read, by name, each with the shortest
/// interval in milliseconds a window asks of it, or `None` when it is only read.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ScriptReads(pub(crate) BTreeMap<&'static str, Option<u64>>);

impl ScriptReads {
    /// Adds a read of `property`, asking `interval`.
    pub(crate) fn read(&mut self, property: &'static str, interval: Option<u64>) {
        let asked = self.0.entry(property).or_insert(None);
        *asked = match (*asked, interval) {
            (Some(asked), Some(interval)) => Some(asked.min(interval)),
            (asked, interval) => asked.or(interval),
        };
    }

    /// The shortest interval asked of any property.
    fn fastest(&self) -> Option<Duration> {
        self.0
            .values()
            .flatten()
            .min()
            .map(|milliseconds| Duration::from_millis(*milliseconds))
    }

    /// The `reads` line; none while nothing is read.
    fn line(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| format!("{}\n", json!({ "reads": self.0 })))
    }
}

/// An ask of the global that a binding calls: the callback and its arguments as JSON text.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ScriptQuery {
    /// The callback's name.
    pub(crate) name: &'static str,
    /// Its arguments, a JSON array.
    pub(crate) args: String,
}

impl fmt::Debug for ScriptQuery {
    /// The arguments may be anything the config passes, so only the name shows.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptQuery")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A callback of the global, by its Slint name, with its arguments.
pub(crate) struct Call {
    pub(crate) name: String,
    pub(crate) args: Vec<Json>,
}

impl fmt::Debug for Call {
    /// The arguments may be anything the config passes, so only their number shows.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call")
            .field("name", &self.name)
            .field("args", &format_args!("[{} hidden]", self.args.len()))
            .finish()
    }
}

impl ActionType for Call {
    // a call a window makes while the program starts reaches it once it runs
    const WAITS: bool = true;
}

/// Why a program's run ended.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ScriptError {
    /// Running or following the program failed.
    #[error(transparent)]
    Process(ProcessError),
}

impl Recover for ScriptError {
    /// A program that isn't there stays unavailable: nothing says when one is installed, and a
    /// changed declaration starts a new actor. Anything else is retried after a backoff.
    fn recovery(&self) -> Recovery {
        match self {
            // a shell inside the program that couldn't find a command ends with its code
            Self::Process(ProcessError::Exited { status, .. })
                if matches!(status.code(), Some(126 | 127)) =>
            {
                Recovery::Unavailable
            }
            Self::Process(error) => error.recovery(),
        }
    }
}

/// One run of the program's actor.
pub(crate) struct Program {
    spec: Spec,
    /// Lines for a followed program's stdin; the other end waits in `unwritten` until it starts.
    lines: mpsc::Sender<String>,
    unwritten: Option<mpsc::Receiver<String>>,
    /// The id each live ask was asked by, in this run.
    ids: Vec<(u64, ScriptQuery)>,
    next_id: u64,
    /// Whether `reads` has started: the next ones are a change.
    reads_held: bool,
    /// An interval program's calls since its last run.
    calls: String,
    runs: Runs,
    /// A line was skipped in this run, and logged.
    warned: bool,
    /// Lists the program in `msg stats` while it runs.
    helper: Counted,
}

/// Where an interval program's runs are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Runs {
    /// None has started.
    Never,
    /// None is out.
    Idle,
    /// One is out.
    Out,
    /// One is out, and another is due after it.
    Due,
}

impl Program {
    fn process(&self) -> Process {
        let (program, arguments) = self
            .spec
            .command
            .split_first()
            .map_or(("", &[][..]), |(program, arguments)| {
                (program.as_str(), arguments)
            });
        Process::program(program, arguments).counted(&self.helper)
    }

    fn follows(&self) -> bool {
        self.spec.interval.is_zero()
    }

    /// Queues `line` for a followed program; a program that doesn't read its stdin loses it.
    fn queue(&self, line: String) {
        match self.lines.try_send(line) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                warn!(
                    global = self.spec.global,
                    "input dropped: the script doesn't read its stdin"
                );
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                debug!(
                    global = self.spec.global,
                    "input dropped: the script doesn't read its stdin"
                );
            }
        }
    }

    fn followed(
        &mut self,
        _global: &&'static str,
        event: ProcessEvent,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ScriptError> {
        match event {
            ProcessEvent::Started(stdin) => {
                if let (Some(stdin), Some(lines)) = (stdin, self.unwritten.take()) {
                    ctx.detach(write_lines(stdin, lines, self.spec.global));
                }
                Ok(())
            }
            ProcessEvent::Line(line) => {
                self.take_line(&line, ctx);
                Ok(())
            }
            ProcessEvent::Ended(error) => Err(ScriptError::Process(error)),
        }
    }

    fn tick(&mut self, ctx: &mut Ctx<Self>) {
        self.run(ctx);
    }

    /// Starts a run of an interval program, or another after the one that is out.
    fn run(&mut self, ctx: &mut Ctx<Self>) {
        if matches!(self.runs, Runs::Out | Runs::Due) {
            self.runs = Runs::Due;
            return;
        }
        let mut input = ctx.needs().wants().line().unwrap_or_default();
        for (id, ask) in &self.ids {
            input.push_str(&ask_line(ask, *id));
        }
        input.push_str(&std::mem::take(&mut self.calls));
        let process = self.process().input(&input);
        self.runs = Runs::Out;
        ctx.spawn(async move { process.run(RUN_LIMIT).await }, Self::ran);
    }

    fn ran(
        &mut self,
        result: Result<Output, ProcessError>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ScriptError> {
        let again = self.runs == Runs::Due;
        self.runs = Runs::Idle;
        let output = result.map_err(ScriptError::Process)?;
        if matches!(output.status.code(), Some(126 | 127)) {
            return Err(ScriptError::Process(ProcessError::Exited {
                command: self.spec.command.first().cloned().unwrap_or_default(),
                status: output.status,
                stderr: output
                    .stderr
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or_default()
                    .to_owned(),
            }));
        }
        self.warned = false;
        for line in output.stdout.lines() {
            self.take_line(line, ctx);
        }
        if again {
            self.run(ctx);
        }
        Ok(())
    }

    fn call(&mut self, Call { name, args }: Call, ctx: &mut Ctx<Self>) {
        let line = call_line(&name, &args);
        if self.follows() {
            self.queue(line);
        } else {
            self.calls.push_str(&line);
            self.run(ctx);
        }
    }

    fn reads_started(&mut self, reads: &ScriptReads, ctx: &mut Ctx<Self>) {
        if std::mem::replace(&mut self.reads_held, true) {
            return self.reads_changed(reads, ctx);
        }
        // an interval program's first run tells it
        if self.follows()
            && let Some(line) = reads.line()
        {
            self.queue(line);
        }
    }

    fn reads_changed(&mut self, reads: &ScriptReads, ctx: &mut Ctx<Self>) {
        if self.follows() {
            // an empty line too: what was read isn't any more
            self.queue(format!("{}\n", json!({ "reads": reads.0 })));
        } else {
            self.run(ctx);
        }
    }

    fn reads_ended(&mut self, _ctx: &mut Ctx<Self>) {
        self.reads_held = false;
    }

    fn asked(&mut self, ask: &ScriptQuery, ctx: &mut Ctx<Self>) {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.ids.push((id, ask.clone()));
        if self.follows() {
            self.queue(ask_line(ask, id));
        } else if self.runs != Runs::Never {
            self.run(ctx);
        }
    }

    fn left(&mut self, ask: &ScriptQuery, ctx: &mut Ctx<Self>) {
        self.ids.retain(|(_, asked)| asked != ask);
        if ctx.published().answers.contains_key(ask) {
            ctx.update(|state| {
                state.answers.remove(ask);
            });
        }
    }

    /// Merges one line the program printed into the state, or keeps it as an answer.
    fn take_line(&mut self, line: &str, ctx: &mut Ctx<Self>) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let problem = match serde_json::from_str::<Json>(line) {
            Ok(Json::Object(_)) if !ctx.published().printed => {
                ctx.update(|state| state.printed = true);
                return self.take_line(line, ctx);
            }
            Ok(Json::Object(object)) if is_answer(&object) => return self.answered(&object, ctx),
            Ok(Json::Object(object)) => return merge(object, ctx),
            Ok(_) => "not a JSON object".to_owned(),
            Err(error) => error.to_string(),
        };
        if !std::mem::replace(&mut self.warned, true) {
            warn!(
                global = self.spec.global,
                problem, "a line of the script was skipped"
            );
        }
    }

    /// Keeps the answer to a live ask.
    fn answered(&self, object: &Object, ctx: &mut Ctx<Self>) {
        let Some(id) = object.get("answer").and_then(Json::as_u64) else {
            return;
        };
        let (Some((_, ask)), Some(value)) = (
            self.ids.iter().find(|(asked, _)| *asked == id),
            object.get("value"),
        ) else {
            return;
        };
        if ctx.published().answers.get(ask) != Some(value) {
            ctx.update(|state| {
                state.answers.insert(ask.clone(), value.clone());
            });
        }
    }
}

/// Merges `object`'s keys into the values, publishing them when one changed.
fn merge(object: Object, ctx: &mut Ctx<Program>) {
    let values = &ctx.published().values;
    if object
        .iter()
        .all(|(key, value)| values.get(key) == Some(value))
    {
        return;
    }
    ctx.update(|state| state.values.extend(object));
}

impl Actor for Program {
    const NAME: &'static str = "script";
    const QUEUE: usize = 64;
    type Config = Spec;
    type State = ScriptState;
    type Wants = ScriptReads;
    type Query = ScriptQuery;
    type Answer = ();
    type Error = ScriptError;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::call);
    }

    fn start(spec: &Spec, _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, ScriptError>> {
        let (lines, unwritten) = mpsc::channel(WRITE_QUEUE);
        std::future::ready(Ok(Self {
            spec: spec.clone(),
            lines,
            unwritten: Some(unwritten),
            ids: Vec::new(),
            next_id: 0,
            reads_held: false,
            calls: String::new(),
            runs: Runs::Never,
            warned: false,
            helper: Counted::shared(HelperKind::Script, &spec.global, spec.global),
        }))
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        // an interval program at rest runs on a call only. The demand before the first one is the
        // default too: a tick then would run without the reads that follow, and they would run it
        // a second time
        if !self.follows() && demand.wants.0.is_empty() && demand.queries.is_empty() {
            return work;
        }
        if self.follows() {
            work.process(
                "program",
                self.spec.global,
                self.process().keep_stdin(),
                Self::followed,
            );
        } else {
            let period = match demand.wants.fastest() {
                Some(asked) if asked < self.spec.interval => asked,
                _ => self.spec.interval,
            };
            work.every("interval", period, Self::tick);
        }
        work.hold_with(
            "reads",
            demand.wants.clone(),
            Self::reads_started,
            Self::reads_ended,
        );
        for ask in &demand.queries {
            work.hold_for("ask", ask.clone(), Self::asked, Self::left);
        }
        work
    }

    async fn wait_for_backend(_spec: &Spec, _cause: &ScriptError) -> Result<(), ScriptError> {
        std::future::pending().await
    }
}

/// Whether a line is an answer: exactly the keys `answer` and `value`.
fn is_answer(object: &Object) -> bool {
    object.len() == 2 && object.contains_key("answer") && object.contains_key("value")
}

fn ask_line(ask: &ScriptQuery, id: u64) -> String {
    format!(
        "{{\"ask\":{},\"args\":{},\"id\":{id}}}\n",
        Json::from(ask.name),
        ask.args
    )
}

fn call_line(name: &str, args: &[Json]) -> String {
    // written by hand: the object's keys would sort, and the call reads better first
    format!(
        "{{\"call\":{},\"args\":{}}}\n",
        Json::from(name),
        Json::from(args)
    )
}

/// Writes the lines it is given to the program's stdin, and keeps taking them after a failed
/// write, so the actor never waits on it.
async fn write_lines(
    mut stdin: ChildStdin,
    mut lines: mpsc::Receiver<String>,
    global: &'static str,
) {
    let mut open = true;
    while let Some(line) = lines.recv().await {
        if open && let Err(error) = stdin.write_all(line.as_bytes()).await {
            debug!(global, %error, "the script doesn't read its stdin");
            open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_to_a_program_are_one_json_line_each() {
        let ask = ScriptQuery {
            name: "weather",
            args: r#"["oslo",2]"#.into(),
        };
        assert_eq!(
            ask_line(&ask, 7),
            "{\"ask\":\"weather\",\"args\":[\"oslo\",2],\"id\":7}\n"
        );
        assert_eq!(
            call_line("pick", &[json!("x"), json!(4)]),
            "{\"call\":\"pick\",\"args\":[\"x\",4]}\n"
        );
        let mut reads = ScriptReads::default();
        assert_eq!(reads.line(), None);
        reads.read("summary", None);
        reads.read("forecast", Some(5000));
        reads.read("forecast", Some(2500));
        reads.read("forecast", None);
        assert_eq!(
            reads.line().as_deref(),
            Some("{\"reads\":{\"forecast\":2500,\"summary\":null}}\n")
        );
        assert_eq!(reads.fastest(), Some(Duration::from_millis(2500)));
    }

    fn spec(interval: Duration) -> Spec {
        Spec {
            global: "Weather",
            command: vec!["true".into()],
            interval,
        }
    }

    fn reading() -> DemandOf<Program> {
        let mut demand = DemandOf::<Program>::default();
        demand.wants.read("summary", None);
        demand
    }

    /// The actor reads its demand from a watch that holds the default until the first one is
    /// sent, so it can reconcile its work with that default first.
    #[tokio::test]
    async fn an_interval_program_does_no_work_while_nothing_is_read_or_asked() {
        let program = Program::start(&spec(Duration::from_secs(3600)), &mut Ctx::detached())
            .await
            .unwrap();
        assert_eq!(
            program
                .work_for(&DemandOf::<Program>::default())
                .described()
                .len(),
            0
        );
        assert_ne!(program.work_for(&reading()).described().len(), 0);
    }

    #[tokio::test]
    async fn a_followed_program_keeps_its_process_while_nothing_is_read_or_asked() {
        let program = Program::start(&spec(Duration::ZERO), &mut Ctx::detached())
            .await
            .unwrap();
        assert_ne!(
            program
                .work_for(&DemandOf::<Program>::default())
                .described()
                .len(),
            0
        );
    }

    #[tokio::test]
    async fn a_call_reaches_a_followed_program_that_nothing_reads() {
        let mut program = Program::start(&spec(Duration::ZERO), &mut Ctx::detached())
            .await
            .unwrap();
        let call = Call {
            name: "refresh".into(),
            args: Vec::new(),
        };
        program.call(call, &mut Ctx::detached());
        let line = program
            .unwritten
            .as_mut()
            .and_then(|lines| lines.try_recv().ok());
        assert_eq!(
            line.as_deref(),
            Some("{\"call\":\"refresh\",\"args\":[]}\n")
        );
    }

    #[tokio::test]
    async fn a_call_runs_an_interval_program_that_nothing_reads() {
        let mut program = Program::start(&spec(Duration::from_secs(3600)), &mut Ctx::detached())
            .await
            .unwrap();
        let call = Call {
            name: "refresh".into(),
            args: Vec::new(),
        };
        program.call(call, &mut Ctx::detached());
        assert_eq!(program.runs, Runs::Out);
    }

    #[test]
    fn debug_of_an_ask_or_a_call_shows_its_name_and_never_an_argument() {
        let ask = ScriptQuery {
            name: "login",
            args: r#"["hunter2"]"#.into(),
        };
        let call = Call {
            name: "login".into(),
            args: vec![json!("hunter2"), json!({"pin": "hunter2"})],
        };
        for shown in [format!("{ask:?}"), format!("{call:?}")] {
            assert!(shown.contains("login"), "{shown}");
            assert!(!shown.contains("hunter2"), "{shown}");
        }
    }

    #[test]
    fn only_exactly_answer_and_value_is_an_answer() {
        let object = |value: Json| match value {
            Json::Object(object) => object,
            _ => Object::new(),
        };
        assert!(is_answer(&object(json!({"answer": 1, "value": 2}))));
        assert!(!is_answer(&object(json!({"answer": 1}))));
        assert!(!is_answer(&object(
            json!({"answer": 1, "value": 2, "x": 3})
        )));
    }
}
