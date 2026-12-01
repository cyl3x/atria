//! The session's fake services from a test: [`Session::fakes`](crate::Session::fakes) is a typed
//! client of the `headless-fakes` control socket (`crates/testing/headless-fakes/src/control.rs`
//! has the protocol).
//!
//! ```ignore
//! let session = Session::require();
//! session.fakes().upower().battery(12, BatteryState::Discharging);
//! session.fakes().network().fail("ActivateConnection", "org.freedesktop.DBus.Error.Failed", "no", Times::Once);
//! // …the test drives the shell…
//! expect(session.fakes().logind()).to_have_called("Suspend").times(1);
//! ```
//!
//! Each fake has a handle with the typed methods of its own commands and the ones every fake has:
//! what it was [`calls`](Handle::calls)ed, a [`fail`](Handle::fail) or [`delay`](Handle::delay) on
//! the next calls of a member, and [`vanish`](Handle::vanish) and [`back`](Handle::back) for a
//! daemon that leaves the bus and returns. `expect(handle).to_have_called(member)` retries like
//! the other expectations.
//!
//! The fakes go back to their scenario's state (their model, call log and faults, and their bus
//! names) when a thread takes the session that did not hold it last: the one test of a runner's
//! process, and each test of a plain `cargo test` run, which a process-wide lock keeps one at a
//! time. A test therefore never puts a fake back itself.
//! [`Session::without_fakes`](crate::Session::without_fakes) puts back whether the fakes run, with
//! their scenario, or stopped if they were.

use std::io::{Read as _, Write as _};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use serde_json::{Value, json};

use crate::expect::Expect;
use crate::{retry, timeout};

/// What a request to the fakes came to.
#[derive(Debug)]
enum Failure {
    /// Nothing answers on the socket: the fakes don't run.
    Unreachable(String),
    /// The fakes answered with an error.
    Refused(String),
}

impl Failure {
    fn message(self) -> String {
        match self {
            Self::Unreachable(message) | Self::Refused(message) => message,
        }
    }
}

/// How long a request waits for its answer: `suspend` waits for the delay inhibitors, at most the
/// scenario's few seconds.
const ANSWER: Duration = Duration::from_secs(60);

fn socket(session: &Path) -> PathBuf {
    session.join("runtime/fakes.sock")
}

fn send(socket: &Path, request: &Value) -> Result<Value, Failure> {
    let unreachable = |error: std::io::Error| {
        Failure::Unreachable(format!(
            "the fakes at {}: {error} (does the session run `headless fakes`?)",
            socket.display()
        ))
    };
    let mut stream = UnixStream::connect(socket).map_err(unreachable)?;
    stream.set_read_timeout(Some(ANSWER)).map_err(unreachable)?;
    stream
        .write_all(request.to_string().as_bytes())
        .map_err(unreachable)?;
    stream.shutdown(Shutdown::Write).map_err(unreachable)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(unreachable)?;
    match serde_json::from_str::<Value>(&reply) {
        Ok(mut reply) => match (reply.get_mut("ok").map(Value::take), reply.get("error")) {
            (Some(ok), _) => Ok(ok),
            (None, Some(Value::String(message))) => Err(Failure::Refused(message.clone())),
            _ => Err(Failure::Refused(format!("an unreadable reply: {reply}"))),
        },
        Err(error) => Err(Failure::Refused(format!(
            "an unreadable reply ({error}): {reply}"
        ))),
    }
}

/// The thread that took the session last, in this process.
static LAST: Mutex<Option<ThreadId>> = Mutex::new(None);

/// Puts the fakes back to their scenario's state when the thread that takes the session is not
/// the one that held it last, which is every test of a thread-per-test run and the one test of a
/// process of its own. A session without fakes is left alone.
pub(crate) fn reset_for_this_thread(session: &Path) {
    let me = std::thread::current().id();
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if *last == Some(me) {
        return;
    }
    *last = Some(me);
    match send(&socket(session), &json!({"fake": "all", "op": "reset"})) {
        Ok(_) | Err(Failure::Unreachable(_)) => {}
        Err(Failure::Refused(message)) => panic!("resetting the fakes: {message}"),
    }
}

/// How often a fault applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Times {
    /// The next call.
    Once,
    /// The next `n` calls.
    Count(u32),
    /// Every call, until [`Handle::clear_faults`] or a reset.
    Always,
}

impl Times {
    fn json(self) -> Value {
        match self {
            Self::Once => json!("once"),
            Self::Count(count) => json!(count),
            Self::Always => json!("always"),
        }
    }
}

/// A call a fake took.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The order of the calls, in the whole process of the fakes.
    pub seq: u64,
    /// The caller's unique bus name; empty for a fake that isn't on a bus.
    pub sender: String,
    pub path: String,
    pub interface: String,
    pub member: String,
    /// The arguments, one JSON value each: a D-Bus value as the JSON value of its type, a
    /// dictionary as an object, a structure as an array.
    pub args: Value,
}

impl Call {
    fn parse(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
        Some(Self {
            seq: value.get("seq")?.as_u64()?,
            sender: text("sender")?,
            path: text("path")?,
            interface: text("interface")?,
            member: text("member")?,
            args: value.get("args")?.clone(),
        })
    }
}

/// The fakes of a session.
#[derive(Debug, Clone)]
pub struct Fakes {
    socket: PathBuf,
}

impl Fakes {
    pub(crate) fn at(session: &Path) -> Self {
        Self {
            socket: socket(session),
        }
    }

    fn handle(&self, fake: &'static str) -> Handle {
        Handle {
            fake,
            socket: self.socket.clone(),
        }
    }

    /// Puts every fake back to its scenario's state: model, call log, faults and names.
    pub fn reset_all(&self) {
        if let Err(failure) = send(&self.socket, &json!({"fake": "all", "op": "reset"})) {
            panic!("resetting the fakes: {}", failure.message());
        }
    }
}

/// What every fake's handle shares.
pub trait Faked {
    /// The generic part of the fake's handle.
    fn handle(&self) -> &Handle;
}

impl<T: Faked + ?Sized> Faked for &T {
    fn handle(&self) -> &Handle {
        (**self).handle()
    }
}

/// The ops every fake has, for one fake.
#[derive(Debug, Clone)]
pub struct Handle {
    fake: &'static str,
    socket: PathBuf,
}

impl Faked for Handle {
    fn handle(&self) -> &Handle {
        self
    }
}

impl Handle {
    fn request(&self, op: &str, mut fields: Value) -> Result<Value, Failure> {
        if let Some(map) = fields.as_object_mut() {
            map.insert("fake".to_owned(), json!(self.fake));
            map.insert("op".to_owned(), json!(op));
        }
        send(&self.socket, &fields)
    }

    fn must(&self, op: &str, fields: Value) -> Value {
        self.request(op, fields)
            .unwrap_or_else(|failure| panic!("the {} fake, {op}: {}", self.fake, failure.message()))
    }

    /// Runs the op of the fake itself `op` with `args`: its output, or the refusal.
    ///
    /// # Errors
    ///
    /// When the fake refuses, or the fakes don't answer.
    pub fn command(&self, op: &str, args: &[&str]) -> Result<String, String> {
        match self.request(op, json!({ "args": args })) {
            Ok(Value::String(text)) => Ok(text),
            Ok(other) => Ok(other.to_string()),
            Err(failure) => Err(failure.message()),
        }
    }

    /// [`Self::command`] for a test body: fails the test with the refusal.
    fn run(&self, op: &str, args: &[&str]) -> String {
        self.command(op, args)
            .unwrap_or_else(|error| panic!("the {} fake, {op} {args:?}: {error}", self.fake))
    }

    /// [`Self::command`] on a thread of its own, for a command that waits (`polkit request`,
    /// `logind suspend`): the test goes on and asks the [`Pending`] when it is done.
    fn run_in_background(&self, op: &str, args: Vec<String>) -> Pending {
        let slot = Arc::new(Mutex::new(None));
        let (handle, op, answer) = (self.clone(), op.to_owned(), Arc::clone(&slot));
        let thread = std::thread::spawn(move || {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let result = handle.command(&op, &args);
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
        });
        Pending {
            slot,
            thread: Some(thread),
        }
    }

    /// The calls the fake took since the last reset or [`Self::clear_calls`], oldest first. The
    /// log keeps the last 1000.
    pub fn calls(&self) -> Vec<Call> {
        let calls = self.must("calls", json!({}));
        calls
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Call::parse)
            .collect()
    }

    /// Forgets the calls so far.
    pub fn clear_calls(&self) {
        self.must("clear_calls", json!({}));
    }

    /// Answers the next calls of `member` with the D-Bus error `error` and `message`. For a fake
    /// that isn't on a bus, `error` is its protocol's own (greetd: `auth_error` or `error`).
    pub fn fail(&self, member: &str, error: &str, message: &str, times: Times) {
        self.must(
            "fail",
            json!({"member": member, "error": error, "message": message, "times": times.json()}),
        );
    }

    /// [`Self::fail`] for the reading or writing of a property.
    pub fn fail_property(
        &self,
        access: Access,
        property: &str,
        error: &str,
        message: &str,
        times: Times,
    ) {
        self.must(
            "fail",
            json!({"member": access.member(), "property": property, "error": error,
                   "message": message, "times": times.json()}),
        );
    }

    /// Holds the reply to the next calls of `member` back by `delay`; the fake answers its other
    /// calls meanwhile.
    pub fn delay(&self, member: &str, delay: Duration, times: Times) {
        self.must(
            "delay",
            json!({"member": member, "ms": millis(delay), "times": times.json()}),
        );
    }

    /// [`Self::delay`] for the reading or writing of a property.
    pub fn delay_property(&self, access: Access, property: &str, delay: Duration, times: Times) {
        self.must(
            "delay",
            json!({"member": access.member(), "property": property, "ms": millis(delay),
                   "times": times.json()}),
        );
    }

    /// Removes every fail and delay.
    pub fn clear_faults(&self) {
        self.must("clear_faults", json!({}));
    }

    /// The daemon leaves the bus: its names are released and calls to its connection fail, so the shell's
    /// service sees `NameOwnerChanged` as for a daemon that stopped.
    pub fn vanish(&self) {
        self.must("vanish", json!({}));
    }

    /// The daemon takes its names again, with the state it left with.
    pub fn back(&self) {
        self.must("back", json!({}));
    }

    /// Puts this fake back to its scenario's state: model, call log, faults and names.
    pub fn reset(&self) {
        self.must("reset", json!({}));
    }
}

fn millis(delay: Duration) -> u64 {
    u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)
}

/// Reading or writing a property, for a fault on one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Get,
    Set,
}

impl Access {
    fn member(self) -> &'static str {
        match self {
            Self::Get => "Get",
            Self::Set => "Set",
        }
    }
}

/// A command that is still running, from [`Logind::suspending`] or [`Polkit::requesting`].
#[derive(Debug)]
#[must_use = "a request that nobody waits for can outlive the test"]
pub struct Pending {
    slot: Arc<Mutex<Option<Result<String, String>>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Pending {
    /// Its answer once it came: the command's output, or the refusal.
    pub fn result(&self) -> Option<Result<String, String>> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether it has answered.
    pub fn is_done(&self) -> bool {
        self.result().is_some()
    }

    /// Waits for the answer: the command's output; fails the test with the refusal.
    pub fn wait(mut self) -> String {
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap_or_default();
        }
        match self.result() {
            Some(Ok(text)) => text,
            Some(Err(error)) => panic!("the fake refused: {error}"),
            None => panic!("the request ended without an answer"),
        }
    }
}

macro_rules! handles {
    ($($(#[$doc:meta])* $name:ident, $method:ident, $fake:literal;)+) => {
        impl Fakes {
            $(
                $(#[$doc])*
                pub fn $method(&self) -> $name {
                    $name(self.handle($fake))
                }
            )+
        }
        $(
            $(#[$doc])*
            #[derive(Debug, Clone)]
            pub struct $name(Handle);

            impl Faked for $name {
                fn handle(&self) -> &Handle {
                    &self.0
                }
            }

            impl std::ops::Deref for $name {
                type Target = Handle;

                fn deref(&self) -> &Handle {
                    &self.0
                }
            }
        )+
    };
}

handles! {
    /// The fake UPower.
    Upower, upower, "upower";
    /// The fake power profiles daemon.
    PowerProfiles, power_profiles, "power-profiles";
    /// The fake logind.
    Logind, logind, "logind";
    /// The fake NetworkManager.
    Network, network, "network";
    /// The fake BlueZ.
    Bluetooth, bluetooth, "bluetooth";
    /// The fake polkitd.
    Polkit, polkit, "polkit";
    /// The fake MPRIS players, all of them.
    Media, media, "media";
    /// The fake tray items, all of them.
    Tray, tray, "tray";
    /// The fake backlight class directory.
    Backlight, backlight, "backlight";
    /// The fake game controllers.
    Pad, pad, "pad";
    /// The fake rfkill device.
    Rfkill, rfkill, "rfkill";
    /// The fake greetd.
    Greetd, greetd, "greetd";
}

/// A battery's state, as UPower reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryState {
    Charging,
    Discharging,
    Empty,
    FullyCharged,
    PendingCharge,
    PendingDischarge,
}

impl BatteryState {
    fn name(self) -> &'static str {
        match self {
            Self::Charging => "charging",
            Self::Discharging => "discharging",
            Self::Empty => "empty",
            Self::FullyCharged => "fully-charged",
            Self::PendingCharge => "pending-charge",
            Self::PendingDischarge => "pending-discharge",
        }
    }
}

impl Upower {
    /// Sets the display device's batteries to `percentage` and `state`, as UPower reports them
    /// after a reading, and announces it.
    pub fn battery(&self, percentage: u32, state: BatteryState) {
        self.run("set", &[&percentage.to_string(), state.name()]);
    }

    /// [`Self::battery`] for the device with that object name (`battery_BAT0`).
    pub fn battery_of(&self, device: &str, percentage: u32, state: BatteryState) {
        self.run("set", &[&percentage.to_string(), state.name(), device]);
    }
}

impl Logind {
    /// Sends the session's `Lock` signal.
    pub fn lock(&self) {
        self.run("lock", &[]);
    }

    /// Sends the session's `Unlock` signal.
    pub fn unlock(&self) {
        self.run("unlock", &[]);
    }

    /// Sends the manager's `PrepareForSleep(true)`.
    pub fn sleep(&self) {
        self.run("sleep", &[]);
    }

    /// Sends the manager's `PrepareForSleep(false)`, as a wake does.
    pub fn wake(&self) {
        self.run("wake", &[]);
    }

    /// The same as [`Self::wake`], as a resume.
    pub fn resume(&self) {
        self.run("resume", &[]);
    }

    /// A suspend: `PrepareForSleep(true)`, then waits until no delay inhibitor of sleep is held,
    /// at most the scenario's delay. Says `inhibitors released` or `the delay ran out`.
    pub fn suspend(&self) -> String {
        self.run("suspend", &[]).trim().to_owned()
    }

    /// [`Self::suspend`] on a thread of its own.
    pub fn suspending(&self) -> Pending {
        self.run_in_background("suspend", Vec::new())
    }

    /// Takes `(what, who, why, mode)` inhibitors in place of every one held, as `ListInhibitors`
    /// lists them and `BlockInhibited` names them; none releases all.
    pub fn holders(&self, holders: &[(&str, &str, &str, &str)]) {
        let words: Vec<&str> = holders
            .iter()
            .flat_map(|(what, who, why, mode)| [*what, *who, *why, *mode])
            .collect();
        self.run("holders", &words);
    }

    /// What the fake logged: the shell's inhibitors and the signals it sent, one line each.
    pub fn log(&self) -> Vec<String> {
        self.run("log", &[]).lines().map(str::to_owned).collect()
    }

    /// Forgets that log.
    pub fn clear_log(&self) {
        self.run("clear", &[]);
    }
}

/// A request for the polkit fake to pass on to the registered agent.
#[derive(Debug, Clone, Default)]
#[must_use = "a request is made by Polkit::request or requesting"]
pub struct PolkitRequest {
    detach: bool,
    action: Option<String>,
    message: Option<String>,
    icon: Option<String>,
    details: Vec<(String, String)>,
    identities: Vec<String>,
    cookie: Option<String>,
}

impl PolkitRequest {
    /// A request as `pkexec true` makes it, for the calling user.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns at once with the cookie, not when the agent has answered.
    pub fn detached(mut self) -> Self {
        self.detach = true;
        self
    }

    pub fn action(mut self, action: &str) -> Self {
        self.action = Some(action.to_owned());
        self
    }

    pub fn message(mut self, message: &str) -> Self {
        self.message = Some(message.to_owned());
        self
    }

    pub fn icon(mut self, icon: &str) -> Self {
        self.icon = Some(icon.to_owned());
        self
    }

    pub fn detail(mut self, key: &str, value: &str) -> Self {
        self.details.push((key.to_owned(), value.to_owned()));
        self
    }

    /// `unix-user:UID` or `unix-group:GID`.
    pub fn identity(mut self, identity: &str) -> Self {
        self.identities.push(identity.to_owned());
        self
    }

    pub fn cookie(mut self, cookie: &str) -> Self {
        self.cookie = Some(cookie.to_owned());
        self
    }

    fn words(&self) -> Vec<String> {
        let mut words = Vec::new();
        if self.detach {
            words.push("--detach".to_owned());
        }
        let options = [
            ("--action", &self.action),
            ("--message", &self.message),
            ("--icon", &self.icon),
            ("--cookie", &self.cookie),
        ];
        for (option, value) in options {
            if let Some(value) = value {
                words.extend([option.to_owned(), value.clone()]);
            }
        }
        for (key, value) in &self.details {
            words.extend(["--detail".to_owned(), format!("{key}={value}")]);
        }
        for identity in &self.identities {
            words.extend(["--identity".to_owned(), identity.clone()]);
        }
        words
    }
}

impl Polkit {
    /// Asks the registered agent to authenticate and waits for its answer: `authorized`, or why
    /// not. A detached request answers with its cookie.
    pub fn request(&self, request: &PolkitRequest) -> String {
        let words = request.words();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        self.run("request", &words).trim().to_owned()
    }

    /// [`Self::request`] on a thread of its own: the test goes on while the agent's dialog asks.
    pub fn requesting(&self, request: &PolkitRequest) -> Pending {
        self.run_in_background("request", request.words())
    }

    /// Cancels the request of `cookie`, or every open one.
    pub fn cancel(&self, cookie: Option<&str>) {
        self.run("cancel", cookie.as_slice());
    }

    /// What the fake took and what the agent answered, one line each.
    pub fn log(&self) -> Vec<String> {
        self.run("log", &[]).lines().map(str::to_owned).collect()
    }

    /// Forgets that log.
    pub fn clear_log(&self) {
        self.run("clear", &[]);
    }
}

impl Backlight {
    /// Writes the device's `brightness`, as a hotkey daemon does, and sends the uevent the kernel
    /// does.
    pub fn set(&self, device: &str, brightness: u32) {
        self.run("set", &[device, &brightness.to_string()]);
    }
}

impl Rfkill {
    /// Soft-blocks the radio, as `rfkill block bluetooth` does.
    pub fn block(&self) {
        self.run("block", &[]);
    }

    /// Lifts the soft block.
    pub fn unblock(&self) {
        self.run("unblock", &[]);
    }

    /// Whether the radio is soft-blocked.
    pub fn blocked(&self) -> bool {
        self.run("status", &[]).trim() == "blocked"
    }
}

/// What kind of controller to plug in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadKind {
    Playstation,
    Xbox,
}

/// A button of a fake controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadButton {
    Up,
    Down,
    Left,
    Right,
    Cross,
    Circle,
    Triangle,
    Square,
    L1,
    R1,
    L2,
    R2,
    Guide,
    Start,
    Select,
    L3,
    R3,
}

impl PadButton {
    fn name(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Cross => "cross",
            Self::Circle => "circle",
            Self::Triangle => "triangle",
            Self::Square => "square",
            Self::L1 => "l1",
            Self::R1 => "r1",
            Self::L2 => "l2",
            Self::R2 => "r2",
            Self::Guide => "guide",
            Self::Start => "start",
            Self::Select => "select",
            Self::L3 => "l3",
            Self::R3 => "r3",
        }
    }
}

impl Pad {
    /// Plugs in a controller; its node's name. A reset plugs out every controller the scenario
    /// doesn't have, so a test doesn't unplug.
    pub fn plug(&self, kind: PadKind) -> String {
        let kind = match kind {
            PadKind::Playstation => "playstation",
            PadKind::Xbox => "xbox",
        };
        self.run("plug", &[kind]).trim().to_owned()
    }

    /// Plugs the controller out.
    pub fn unplug(&self, node: &str) {
        self.run("unplug", &[node]);
    }

    /// Presses a button of the first controller and lets it go.
    pub fn tap(&self, button: PadButton) {
        self.run("tap", &[button.name()]);
    }

    pub fn press(&self, button: PadButton) {
        self.run("press", &[button.name()]);
    }

    pub fn release(&self, button: PadButton) {
        self.run("release", &[button.name()]);
    }

    /// Moves the left stick, each axis from -1 to 1.
    pub fn stick(&self, x: f64, y: f64) {
        self.run("stick", &[&x.to_string(), &y.to_string()]);
    }

    /// The plugged controllers, one line each.
    pub fn status(&self) -> String {
        self.run("status", &[]).trim().to_owned()
    }
}

/// An expectation on what a fake was called, started by `expect(handle).to_have_called(member)`.
/// Each narrowing retries like [`expect`](crate::expect) does, until 5 s.
#[derive(Debug)]
pub struct Called<'f> {
    handle: &'f Handle,
    member: String,
    args: Option<Value>,
}

impl<F: Faked> Expect<F> {
    /// The fake took a call of `member`. Narrow it with [`Called::with_args`] and
    /// [`Called::times`].
    pub fn to_have_called(&self, member: &str) -> Called<'_> {
        let called = Called {
            handle: self.0.handle(),
            member: member.to_owned(),
            args: None,
        };
        called.hold(|matching| !matching.is_empty(), "to have been called");
        called
    }

    /// The fake has taken no call of `member` so far. It is checked once, so it passes before a
    /// call that is still on its way: wait for what would make the call first.
    pub fn to_not_have_called(&self, member: &str) {
        let called = Called {
            handle: self.0.handle(),
            member: member.to_owned(),
            args: None,
        };
        let matching = called.matching();
        assert!(
            matching.is_empty(),
            "expected the {} fake not to have been called {member}; it was:\n{}",
            called.handle.fake,
            list(&matching)
        );
    }
}

#[expect(
    clippy::return_self_not_must_use,
    reason = "each step checks as it goes, so the last one need not be used"
)]
impl Called<'_> {
    fn matching(&self) -> Vec<Call> {
        self.handle
            .calls()
            .into_iter()
            .filter(|call| {
                call.member == self.member
                    && self.args.as_ref().is_none_or(|args| *args == call.args)
            })
            .collect()
    }

    fn describe(&self) -> String {
        match &self.args {
            Some(args) => format!("{} with {args}", self.member),
            None => self.member.clone(),
        }
    }

    fn hold(&self, holds: impl Fn(&[Call]) -> bool, wanted: &str) {
        let seen = retry(timeout(), || {
            if holds(&self.matching()) {
                Ok(())
            } else {
                Err(list(&self.handle.calls()))
            }
        });
        if let Err(seen) = seen {
            panic!(
                "expected the {} fake {wanted}: {}; calls seen:\n{seen}",
                self.handle.fake,
                self.describe()
            );
        }
    }

    /// Some call of the member had exactly these arguments (the array of them as JSON).
    pub fn with_args(mut self, args: Value) -> Self {
        self.args = Some(args);
        self.hold(|matching| !matching.is_empty(), "to have been called");
        self
    }

    /// The member was called (with those arguments, after [`Self::with_args`]) exactly `count`
    /// times. A call that comes after the count was met is not seen: it is the count at the moment
    /// it holds.
    pub fn times(self, count: usize) -> Self {
        self.hold(
            |matching| matching.len() == count,
            &format!("to have been called {count} times"),
        );
        self
    }
}

fn list(calls: &[Call]) -> String {
    if calls.is_empty() {
        return "  none".to_owned();
    }
    calls
        .iter()
        .map(|call| {
            format!(
                "  {} {}.{} {} {}",
                call.seq, call.interface, call.member, call.path, call.args
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs `headless-fakes ARGS` as a person does at a prompt, and returns its stdout, or its failure
/// with what it said on stderr: for a script that carries the words as text (the walks in
/// docs/testing.md). A test uses [`Session::fakes`](crate::Session::fakes).
///
/// # Errors
///
/// When `headless-fakes` can't run, or refuses the command.
pub fn try_fakes(args: &[&str]) -> Result<String, String> {
    let output = Command::new("headless-fakes")
        .args(args)
        .output()
        .map_err(|error| {
            format!("headless-fakes, which `headless run` puts on the path: {error}")
        })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// [`try_fakes`] for a script step: fails with the refusal.
pub fn fakes(args: &[&str]) -> String {
    try_fakes(args).unwrap_or_else(|error| panic!("headless-fakes {args:?}: {error}"))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;
    use crate::expect;

    /// A stand-in for the fakes' socket: what it was asked, and `reply` to each request.
    struct Stub {
        dir: tempfile::TempDir,
        fakes: Fakes,
        asked: Arc<Mutex<Vec<Value>>>,
    }

    impl Stub {
        fn serving(reply: impl Fn(&Value) -> Value + Send + 'static) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("runtime")).unwrap();
            let listener = UnixListener::bind(socket(dir.path())).unwrap();
            let asked = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&asked);
            std::thread::spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    let mut text = String::new();
                    if stream.read_to_string(&mut text).is_err() {
                        continue;
                    }
                    let request: Value = serde_json::from_str(&text).unwrap();
                    let answer = reply(&request);
                    seen.lock().unwrap().push(request);
                    stream.write_all(answer.to_string().as_bytes()).unwrap();
                }
            });
            Self {
                fakes: Fakes::at(dir.path()),
                dir,
                asked,
            }
        }

        fn asked(&self) -> Vec<Value> {
            self.asked.lock().unwrap().clone()
        }
    }

    fn call(member: &str, args: &Value, seq: u64) -> Value {
        json!({"seq": seq, "sender": ":1.9", "path": "/org/freedesktop/login1",
               "interface": "org.freedesktop.login1.Manager", "member": member, "args": args})
    }

    #[test]
    fn a_typed_method_sends_the_fake_the_op_and_the_words() {
        let stub = Stub::serving(|_| json!({"ok": ""}));
        stub.fakes.upower().battery(42, BatteryState::Discharging);
        stub.fakes.backlight().set("intel_backlight", 80);
        stub.fakes.pad().stick(1.0, 0.5);
        let polkit = PolkitRequest::new()
            .cookie("c1")
            .message("a message")
            .detail("k", "v")
            .detached();
        stub.fakes.polkit().request(&polkit);
        assert_eq!(
            stub.asked(),
            [
                json!({"fake": "upower", "op": "set", "args": ["42", "discharging"]}),
                json!({"fake": "backlight", "op": "set", "args": ["intel_backlight", "80"]}),
                json!({"fake": "pad", "op": "stick", "args": ["1", "0.5"]}),
                json!({"fake": "polkit", "op": "request", "args": [
                    "--detach", "--message", "a message", "--cookie", "c1", "--detail", "k=v"]}),
            ]
        );
    }

    #[test]
    fn faults_and_the_daemon_ops_are_requests_of_their_own() {
        let stub = Stub::serving(|_| json!({"ok": null}));
        let network = stub.fakes.network();
        network.fail("ActivateConnection", "org.E", "no", Times::Count(2));
        network.fail_property(Access::Get, "State", "org.E", "no", Times::Always);
        network.delay("Reload", Duration::from_millis(1500), Times::Once);
        network.delay_property(
            Access::Set,
            "Enabled",
            Duration::from_millis(5),
            Times::Once,
        );
        network.clear_faults();
        network.vanish();
        network.back();
        network.reset();
        stub.fakes.reset_all();
        let ops: Vec<String> = stub
            .asked()
            .iter()
            .map(|request| format!("{} {}", request["fake"], request["op"]))
            .collect();
        assert_eq!(
            ops,
            [
                r#""network" "fail""#,
                r#""network" "fail""#,
                r#""network" "delay""#,
                r#""network" "delay""#,
                r#""network" "clear_faults""#,
                r#""network" "vanish""#,
                r#""network" "back""#,
                r#""network" "reset""#,
                r#""all" "reset""#,
            ]
        );
        let asked = stub.asked();
        assert_eq!(
            asked[0],
            json!({"fake": "network", "op": "fail", "member": "ActivateConnection",
                   "error": "org.E", "message": "no", "times": 2})
        );
        assert_eq!(
            asked[1],
            json!({"fake": "network", "op": "fail", "member": "Get", "property": "State",
                   "error": "org.E", "message": "no", "times": "always"})
        );
        assert_eq!(asked[2]["ms"], 1500);
        assert_eq!(asked[3]["member"], "Set");
    }

    #[test]
    fn a_refusal_comes_back_as_the_message() {
        let stub = Stub::serving(|_| json!({"error": "no fake nope"}));
        let refused = stub.fakes.rfkill().command("block", &[]);
        assert_eq!(refused, Err("no fake nope".to_owned()));
    }

    #[test]
    fn calls_are_read_and_the_expectation_matches_member_arguments_and_count() {
        let stub = Stub::serving(|request| match request["op"].as_str() {
            Some("calls") => json!({"ok": [
                call("Suspend", &json!([false]), 4),
                call("CanSuspend", &json!([]), 3),
                call("Suspend", &json!([true]), 5),
            ]}),
            _ => json!({"ok": null}),
        });
        let logind = stub.fakes.logind();
        let calls = logind.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].member, "Suspend");
        assert_eq!(calls[0].args, json!([false]));

        expect(&logind).to_have_called("CanSuspend").times(1);
        expect(&logind)
            .to_have_called("Suspend")
            .with_args(json!([true]))
            .times(1);
        expect(&logind).to_have_called("Suspend").times(2);
        expect(&logind).to_not_have_called("Hibernate");
    }

    #[test]
    #[should_panic(expected = "not to have been called Suspend")]
    fn a_call_that_was_made_fails_to_not_have_called() {
        let stub = Stub::serving(|_| json!({"ok": [call("Suspend", &json!([false]), 1)]}));
        expect(&stub.fakes.logind()).to_not_have_called("Suspend");
    }

    #[test]
    fn the_fakes_are_reset_when_another_thread_takes_the_session() {
        let stub = Stub::serving(|_| json!({"ok": null}));
        let session = stub.dir.path().to_owned();
        let resets = || {
            stub.asked()
                .iter()
                .filter(|request| request["op"] == "reset")
                .count()
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                reset_for_this_thread(&session);
                // the same test taking the session again is not a new test
                reset_for_this_thread(&session);
            });
        });
        assert_eq!(resets(), 1);
        std::thread::scope(|scope| {
            scope.spawn(|| reset_for_this_thread(&session));
        });
        assert_eq!(resets(), 2);
    }

    #[test]
    fn a_session_without_fakes_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        // no socket: nothing to reset, and nothing fails
        std::thread::scope(|scope| {
            scope.spawn(|| reset_for_this_thread(dir.path()));
        });
    }
}
