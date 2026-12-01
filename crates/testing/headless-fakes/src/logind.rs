//! A fake logind on the system bus, as far as a greeter's power actions go: its manager answers
//! `CanPowerOff`, `CanReboot`, `CanSuspend`, and `CanHibernate` from the scenario, and logs
//! `PowerOff`, `Reboot`, `Suspend`, and `Hibernate` without doing anything. It also knows one
//! session, session `1`, which `GetSessionByPID` and `GetSession` answer for any process: what the
//! polkit agent asks to register itself. `headless-fakes logind sleep|wake` sends the manager's
//! `PrepareForSleep` as a suspend and a resume do. `Inhibit` hands out a descriptor, and
//! `headless-fakes logind suspend` waits until the delay inhibitors of sleep are released, at most
//! the scenario's delay, and prints `inhibitors released` or `the delay ran out`. The manager's
//! `BlockInhibited` is the `what` of the `block` and `hidden` inhibitors held (`sleep:idle`),
//! announced with `PropertiesChanged` as they come and go, and `ListInhibitors` lists all but the
//! `hidden` ones: what a config's idle inhibition reads. `headless-fakes logind holders [WHAT WHO
//! WHY MODE]…` takes those inhibitors in place of every one held, with none to release them.
//!
//! The services' tests serve the same fake on their own bus with [`Logind`]: it also has a second
//! session, takes the calls that change something (a power action, `Terminate`, `SetBrightness`)
//! and hands each to the test as a line, and a test changes its answers, holders and hints.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncReadExt as _;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info};
use zbus::{OwnedFd, Variant};

use crate::Error;
use crate::backlight::{self, Sysfs};
use crate::bus::{self, Call, Method, Reply, Served, Spec, Tree};
use crate::control::{Fake, Part, Registry};

const LOGIND: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
/// The session `GetSessionByPID` finds, with the id `1`.
pub const SESSION_PATH: &str = "/org/freedesktop/login1/session/_31";
/// A second session, with the id `2`, for a test to see that a call ends only the one it means.
pub const OTHER_SESSION_PATH: &str = "/org/freedesktop/login1/session/_32";
/// logind's alias for the caller's own session.
const AUTO_PATH: &str = "/org/freedesktop/login1/session/auto";
const USER: &str = "org.freedesktop.login1.User";
const USER_PATH: &str = "/org/freedesktop/login1/user/_1000";
/// The user id `ListInhibitors` lists for an inhibitor whose holder a test doesn't name.
pub const TEST_USER: u32 = 1000;
/// The ids `LockSession` takes: the one session's, and logind's name for the caller's own.
const SESSION_IDS: [&str; 2] = ["1", "auto"];
const NO_SESSION: &str = "org.freedesktop.login1.NoSuchSession";
const NO_SESSION_FOR_PID: &str = "org.freedesktop.login1.NoSessionForPID";

/// The `[logind]` section: what each `Can…` answers.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Scenario {
    can_power_off: Answer,
    can_reboot: Answer,
    can_suspend: Answer,
    can_hibernate: Answer,
    /// How long `suspend` waits for delay inhibitors: logind's `InhibitDelayMaxSec`.
    #[serde(default = "five_seconds")]
    inhibit_delay_max_sec: u64,
}

fn five_seconds() -> u64 {
    5
}

/// An inhibitor lock taken with `Inhibit`, until its file descriptor is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    id: u64,
    what: String,
    who: String,
    why: String,
    mode: String,
    /// The account that took it, as `ListInhibitors` lists it.
    uid: u32,
}

impl Holder {
    fn delays_sleep(&self) -> bool {
        self.mode == "delay" && self.what.split(':').any(|what| what == "sleep")
    }
}

/// logind's `BlockInhibited`: the sorted, colon-separated union of what the `block` inhibitors
/// hold.
fn block_inhibited(holders: &[Holder]) -> String {
    let mut what: Vec<&str> = holders
        .iter()
        .filter(|holder| holder.mode == "block" || holder.mode == "hidden")
        .flat_map(|holder| holder.what.split(':'))
        .collect();
    what.sort_unstable();
    what.dedup();
    what.join(":")
}

/// The fake's state: the scenario, who holds an inhibitor, and the log.
#[derive(Debug)]
pub(crate) struct Model {
    scenario: Scenario,
    holders: watch::Sender<Vec<Holder>>,
    next_holder: u64,
    /// The session's `LockedHint`, as `SetLockedHint` left it.
    locked_hint: bool,
    /// The values of `SetLockedHint`, in the order they came.
    hints: Vec<bool>,
    log: Vec<String>,
    /// The calls that change something, as lines, for a test.
    acts: mpsc::UnboundedSender<String>,
    /// How often `CanPowerOff` was asked.
    reads: u32,
    /// How often `ListInhibitors` was asked.
    listings: u32,
    /// `GetSessionByPID` finds no session: a shell run as a systemd user service.
    outside: bool,
    /// `PowerOff` is taken and then never answered.
    hangs_on_power_off: bool,
    /// What `SetBrightness` writes, as the kernel does: the backlight class, and the leds class.
    sysfs: Option<Arc<Sysfs>>,
    leds: Option<Arc<Sysfs>>,
    /// The next `SetBrightness` calls to refuse, and to take and never answer.
    refusals: u32,
    hangs: u32,
    /// The next `SetBrightness` calls that wait this long before they act.
    slows: u32,
    slow_by: Duration,
    /// How long each `Can…` call waits before it answers.
    can_by: Duration,
}

impl Model {
    /// The state of the scenario: what a test changed in the answers, the hint, the log and the
    /// faults it set through the methods of [`Logind`]. The inhibitors held stay, as their holders
    /// own them.
    fn reset(&mut self, at_start: &Scenario) {
        self.scenario = at_start.clone();
        self.locked_hint = false;
        self.hints.clear();
        self.log.clear();
        self.reads = 0;
        self.listings = 0;
        self.outside = false;
        self.hangs_on_power_off = false;
        self.refusals = 0;
        self.hangs = 0;
        self.slows = 0;
        self.slow_by = Duration::ZERO;
        self.can_by = Duration::ZERO;
    }
}

/// logind's answers: allowed, refused, allowed after polkit asks for a password, or not supported
/// by the hardware.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Answer {
    Yes,
    No,
    Challenge,
    Na,
}

impl Answer {
    fn text(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Challenge => "challenge",
            Self::Na => "na",
        }
    }
}

const METHODS: &[Method] = &[
    can("CanPowerOff"),
    can("CanReboot"),
    can("CanSuspend"),
    can("CanHibernate"),
    act("PowerOff"),
    act("Reboot"),
    act("Suspend"),
    act("Hibernate"),
    Method::new(MANAGER, "GetSessionByPID", &["u"], &["o"]),
    Method::new(MANAGER, "GetSession", &["s"], &["o"]),
    Method::new(MANAGER, "GetUser", &["u"], &["o"]),
    Method::new(MANAGER, "Inhibit", &["s", "s", "s", "s"], &["h"]),
    Method::new(MANAGER, "ListInhibitors", &[], &["a(ssssuu)"]),
    Method::new(MANAGER, "LockSession", &["s"], &[]),
    Method::new(MANAGER, "UnlockSession", &["s"], &[]),
    Method::new(MANAGER, "LockSessions", &[], &[]),
    Method::new(MANAGER, "UnlockSessions", &[], &[]),
    Method::new(SESSION, "SetLockedHint", &["b"], &[]),
    Method::new(SESSION, "Terminate", &[], &[]),
    Method::new(SESSION, "SetBrightness", &["s", "s", "u"], &[]),
];

const fn can(name: &'static str) -> Method {
    Method::new(MANAGER, name, &[], &["s"])
}

const fn act(name: &'static str) -> Method {
    Method::new(MANAGER, name, &["b"], &[])
}

pub(crate) async fn start(
    address: &str,
    scenario: Scenario,
    session: &Path,
    registry: &Registry,
) -> Result<(), Error> {
    let at_start = scenario.clone();
    let (logind, _lines) = Logind::start(address, scenario).await?;
    let backlight = Sysfs::at(
        backlight::directory(session),
        backlight::uevent_socket(session),
    )
    .map_err(|source| Error::Write {
        path: backlight::directory(session),
        source,
    })?;
    logind.writes_brightness_to(backlight).await;
    let leds = Sysfs::leds(
        backlight::leds_directory(session),
        backlight::uevent_socket(session),
    )
    .map_err(|source| Error::Write {
        path: backlight::leds_directory(session),
        source,
    })?;
    logind.writes_leds_to(leds).await;
    let served = Arc::clone(&logind.served);
    served.restore_with(move |model| model.reset(&at_start));
    let part = Arc::clone(&served) as Arc<dyn Part>;
    registry.register(Fake::new("logind", vec![part]).with(move |op, args| {
        let served = Arc::clone(&served);
        async move { control(&served, &op, &args).await }
    }));
    Ok(())
}

/// A logind on the bus at an address, until the runtime that started it ends.
#[derive(Debug)]
pub struct Logind {
    served: Arc<Served<Model>>,
}

impl Logind {
    /// Connects to the bus at `address` and takes logind's name there, on the runtime this is
    /// called in. Every call that changes something is also a line on the returned receiver:
    /// `PowerOff interactive=true` (and `Reboot`, `Suspend`, `Hibernate`), `Terminate 1`,
    /// `SetBrightness backlight NAME VALUE`, `SetLockedHint true`.
    ///
    /// # Errors
    ///
    /// When the bus can't be reached or the name has an owner.
    pub async fn start(
        address: &str,
        scenario: Scenario,
    ) -> Result<(Self, mpsc::UnboundedReceiver<String>), Error> {
        let (acts, lines) = mpsc::unbounded_channel();
        let (connection, calls) = bus::connect(address).await?;
        let served = Served::new(
            connection,
            Model {
                scenario,
                holders: watch::channel(Vec::new()).0,
                next_holder: 0,
                locked_hint: false,
                hints: Vec::new(),
                log: Vec::new(),
                acts,
                reads: 0,
                listings: 0,
                outside: false,
                hangs_on_power_off: false,
                sysfs: None,
                leds: None,
                refusals: 0,
                hangs: 0,
                slows: 0,
                slow_by: Duration::ZERO,
                can_by: Duration::ZERO,
            },
            Spec {
                name: "logind",
                render,
                methods: METHODS,
                object_manager: None,
                quiet: &[],
                unannounced: &[],
            },
        );
        bus::serve(Arc::clone(&served), calls, call);
        served.own(LOGIND).await?;
        Ok((Self { served }, lines))
    }

    /// The scenario that allows every action.
    pub fn permissive() -> Scenario {
        Scenario {
            can_power_off: Answer::Yes,
            can_reboot: Answer::Yes,
            can_suspend: Answer::Yes,
            can_hibernate: Answer::Yes,
            inhibit_delay_max_sec: 5,
        }
    }

    /// Changes what `CanPowerOff`, `CanReboot`, `CanSuspend` and `CanHibernate` answer.
    pub async fn set_can(&self, can: [Answer; 4]) {
        self.served
            .change(|model| {
                let [power_off, reboot, suspend, hibernate] = can;
                model.scenario.can_power_off = power_off;
                model.scenario.can_reboot = reboot;
                model.scenario.can_suspend = suspend;
                model.scenario.can_hibernate = hibernate;
            })
            .await;
    }

    /// How often `CanPowerOff` was asked: once per reading of the answers.
    pub fn power_off_reads(&self) -> u32 {
        self.served.read(|model| model.reads)
    }

    /// How often `ListInhibitors` was asked.
    pub fn list_inhibitors_calls(&self) -> u32 {
        self.served.read(|model| model.listings)
    }

    /// `GetSessionByPID` finds no session, as for a shell run as a systemd user service; `GetSession`
    /// still finds one for `auto`.
    pub async fn set_outside(&self) {
        self.served.change(|model| model.outside = true).await;
    }

    /// `PowerOff` is taken and then never answered.
    pub async fn hang_on_power_off(&self) {
        self.served
            .change(|model| model.hangs_on_power_off = true)
            .await;
    }

    /// `SetBrightness` writes the attribute and sends the class's uevent, as logind and the
    /// kernel do.
    pub async fn writes_brightness_to(&self, sysfs: Sysfs) {
        let sysfs = Arc::new(sysfs);
        self.served.change(|model| model.sysfs = Some(sysfs)).await;
    }

    /// `SetBrightness` of the `leds` subsystem writes the attribute, as logind does; the kernel
    /// sends no uevent for it.
    pub async fn writes_leds_to(&self, sysfs: Sysfs) {
        let sysfs = Arc::new(sysfs);
        self.served.change(|model| model.leds = Some(sysfs)).await;
    }

    /// The next `SetBrightness` calls are refused as for a session that isn't in the foreground.
    pub async fn refuse_brightness(&self, calls: u32) {
        self.served.change(|model| model.refusals = calls).await;
    }

    /// The next `SetBrightness` calls are taken and never answered.
    pub async fn hang_brightness(&self, calls: u32) {
        self.served.change(|model| model.hangs = calls).await;
    }

    /// The next `SetBrightness` calls are answered `delay` late: they take the call, wait, and
    /// then act.
    pub async fn slow_brightness(&self, calls: u32, delay: Duration) {
        self.served
            .change(|model| {
                model.slows = calls;
                model.slow_by = delay;
            })
            .await;
    }

    /// Every `Can…` call is answered `delay` late, as logind is while polkit decides.
    pub async fn slow_can(&self, delay: Duration) {
        self.served.change(|model| model.can_by = delay).await;
    }

    /// Sets the session's `LockedHint` and announces it, as logind does.
    pub async fn set_locked_hint(&self, locked: bool) {
        self.served.change(|model| model.locked_hint = locked).await;
    }

    /// The values of `SetLockedHint` so far.
    pub fn hints(&self) -> Vec<bool> {
        self.served.read(|model| model.hints.clone())
    }

    /// Takes the inhibitors `(what, who, why, mode)` in place of every one held, and announces
    /// `BlockInhibited`. The mode `hidden` blocks like `block` but isn't listed.
    pub async fn set_holders(&self, holders: &[(&str, &str, &str, &str)]) {
        let holders: Vec<_> = holders
            .iter()
            .map(|(what, who, why, mode)| (*what, *who, *why, *mode, TEST_USER))
            .collect();
        self.set_holders_of(&holders).await;
    }

    /// Like [`set_holders`](Self::set_holders), each inhibitor with the user id that took it.
    pub async fn set_holders_of(&self, holders: &[(&str, &str, &str, &str, u32)]) {
        set_holders(&self.served, holders).await;
    }

    /// The inhibitors held now, as `(what, who, why, mode)`.
    pub fn held(&self) -> Vec<(String, String, String, String)> {
        self.served.read(|model| {
            model
                .holders
                .borrow()
                .iter()
                .map(|holder| {
                    (
                        holder.what.clone(),
                        holder.who.clone(),
                        holder.why.clone(),
                        holder.mode.clone(),
                    )
                })
                .collect()
        })
    }

    /// How many inhibitors were taken, released or not.
    pub fn taken(&self) -> usize {
        self.served
            .read(|model| usize::try_from(model.next_holder).unwrap_or(usize::MAX))
    }

    /// Whether the `number`th inhibitor taken (from 1) was released.
    pub fn released(&self, number: u64) -> bool {
        self.served.read(|model| {
            number <= model.next_holder
                && !model
                    .holders
                    .borrow()
                    .iter()
                    .any(|holder| holder.id == number)
        })
    }

    /// Sends the session's `Lock` or `Unlock` signal.
    pub async fn session_signal(&self, signal: &str) {
        session_signal(&self.served, signal).await;
    }

    /// Sends the manager's `PrepareForSleep`.
    pub async fn prepare_for_sleep(&self, sleeping: bool) {
        prepare_for_sleep(&self.served, sleeping).await;
    }

    /// Sends the manager's `SessionRemoved`.
    pub async fn session_removed(&self, id: &str, path: &str) {
        self.served
            .emit(
                PATH,
                MANAGER,
                "SessionRemoved",
                &(id, bus::object_path(path)),
            )
            .await;
    }
}

/// Takes `holders` in place of every inhibitor held, and announces `BlockInhibited`.
async fn set_holders(served: &Served<Model>, holders: &[(&str, &str, &str, &str, u32)]) {
    served
        .change(|model| {
            let mut next = model.next_holder;
            let holders = holders
                .iter()
                .map(|(what, who, why, mode, uid)| {
                    next += 1;
                    Holder {
                        id: next,
                        what: (*what).to_owned(),
                        who: (*who).to_owned(),
                        why: (*why).to_owned(),
                        mode: (*mode).to_owned(),
                        uid: *uid,
                    }
                })
                .collect();
            model.next_holder = next;
            model.holders.send_replace(holders);
        })
        .await;
}

async fn control(served: &Served<Model>, op: &str, args: &[String]) -> Result<String, String> {
    let known = [
        "lock", "unlock", "sleep", "wake", "resume", "suspend", "clear", "log",
    ];
    if known.contains(&op) && !args.is_empty() {
        return Err(format!("logind {op} takes no words"));
    }
    match op {
        "lock" => session_signal(served, "Lock").await,
        "unlock" => session_signal(served, "Unlock").await,
        "sleep" | "wake" => prepare_for_sleep(served, op == "sleep").await,
        "resume" => prepare_for_sleep(served, false).await,
        "suspend" => {
            prepare_for_sleep(served, true).await;
            let waited = wait_for_delay_inhibitors(served).await;
            note(served, "the machine sleeps").await;
            info!("logind: the machine sleeps");
            return Ok(format!("{waited}\n"));
        }
        "clear" => served.change(|model| model.log.clear()).await,
        "holders" => {
            let (quads, rest) = args.as_chunks::<4>();
            if !rest.is_empty() {
                return Err("logind holders takes WHAT WHO WHY MODE, any number of times".into());
            }
            let holders: Vec<_> = quads
                .iter()
                .map(|[what, who, why, mode]| {
                    (
                        what.as_str(),
                        who.as_str(),
                        why.as_str(),
                        mode.as_str(),
                        TEST_USER,
                    )
                })
                .collect();
            set_holders(served, &holders).await;
        }
        "log" => {
            let log = served.read(|model| model.log.clone());
            return Ok(log.join("\n") + if log.is_empty() { "" } else { "\n" });
        }
        _ => return Err(String::new()),
    }
    Ok(String::new())
}

/// Adds a line to the log.
async fn note(served: &Served<Model>, line: impl Into<String>) {
    let line = line.into();
    served.change(|model| model.log.push(line)).await;
}

/// Sends the session's `Lock` or `Unlock` from the fake's own connection, as logind does.
async fn session_signal(served: &Served<Model>, signal: &str) {
    served.emit(SESSION_PATH, SESSION, signal, &()).await;
    note(served, signal).await;
    info!(signal, "logind: session signal");
}

async fn prepare_for_sleep(served: &Served<Model>, sleeping: bool) {
    served
        .emit(PATH, MANAGER, "PrepareForSleep", &sleeping)
        .await;
    note(served, format!("PrepareForSleep {sleeping}")).await;
    info!(sleeping, "logind: PrepareForSleep");
}

/// Waits until no delay inhibitor of sleep is held, at most the scenario's delay; what happened,
/// in a few words.
async fn wait_for_delay_inhibitors(served: &Served<Model>) -> &'static str {
    let (mut holders, limit) = served.read(|model| {
        (
            model.holders.subscribe(),
            Duration::from_secs(model.scenario.inhibit_delay_max_sec),
        )
    });
    let released = tokio::time::timeout(
        limit,
        holders.wait_for(|held| !held.iter().any(Holder::delays_sleep)),
    )
    .await
    .is_ok();
    if released {
        "inhibitors released"
    } else {
        note(served, "the delay ran out with inhibitors held").await;
        "the delay ran out"
    }
}

/// Hands out an inhibitor: one end of a socket pair, whose other end this keeps and waits on, so
/// that the holder closing its descriptor ends the lock as it does with logind's pipe.
async fn inhibit(
    served: &Arc<Served<Model>>,
    what: &str,
    who: &str,
    why: &str,
    mode: &str,
) -> Option<OwnedFd> {
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().ok()?;
    ours.set_nonblocking(true).ok()?;
    let mut watched = UnixStream::from_std(ours).ok()?;
    let holder = served.change(|model| {
        model.next_holder += 1;
        let holder = Holder {
            id: model.next_holder,
            what: what.to_owned(),
            who: who.to_owned(),
            why: why.to_owned(),
            mode: mode.to_owned(),
            uid: TEST_USER,
        };
        model.holders.send_modify(|held| held.push(holder.clone()));
        holder
    });
    let holder = holder.await;
    note(served, format!("Inhibit {what} {who} {mode}")).await;
    let served = Arc::clone(served);
    tokio::spawn(async move {
        let mut byte = [0_u8; 1];
        // nobody writes: it returns when the holder's end is closed
        watched.read(&mut byte).await.unwrap_or_default();
        served
            .change(|model| {
                model
                    .holders
                    .send_modify(|held| held.retain(|other| other.id != holder.id));
            })
            .await;
        note(
            &served,
            format!("inhibitor released {} {}", holder.what, holder.who),
        )
        .await;
        info!(
            what = holder.what,
            who = holder.who,
            "logind: inhibitor released"
        );
    });
    Some(OwnedFd::from(std::os::fd::OwnedFd::from(theirs)))
}

fn render(model: &Model) -> Tree {
    let mut tree = Tree::default();
    tree.add(
        PATH,
        MANAGER,
        bus::props([
            (
                "InhibitDelayMaxUSec",
                (model.scenario.inhibit_delay_max_sec * 1_000_000).into(),
            ),
            (
                "BlockInhibited",
                block_inhibited(&model.holders.borrow()).into(),
            ),
        ]),
    );
    for (path, id) in [
        (SESSION_PATH, "1"),
        (AUTO_PATH, "1"),
        (OTHER_SESSION_PATH, "2"),
    ] {
        tree.add(
            path,
            SESSION,
            bus::props([
                ("Id", id.into()),
                ("LockedHint", (model.locked_hint && id == "1").into()),
            ]),
        );
    }
    tree.add(
        USER_PATH,
        USER,
        bus::props([
            ("UID", 1000_u32.into()),
            ("Name", "headless".into()),
            (
                "Display",
                Variant::from(("1".to_owned(), bus::object_path(SESSION_PATH))),
            ),
        ]),
    );
    tree
}

/// Records a call that changes something: in the log, and as a line for a test.
async fn record(served: &Served<Model>, line: String) {
    served.read(|model| {
        // nobody listens in the session, where the receiver is dropped
        drop(model.acts.send(line.clone()));
    });
    note(served, line).await;
}

async fn session_call(served: &Arc<Served<Model>>, call: &Call) -> Reply {
    let id = if call.path == OTHER_SESSION_PATH {
        "2"
    } else {
        "1"
    };
    match call.member.as_str() {
        "SetLockedHint" => match call.args::<(bool,)>() {
            Ok((locked,)) => {
                served
                    .change(|model| {
                        model.locked_hint = locked;
                        model.hints.push(locked);
                    })
                    .await;
                record(served, format!("SetLockedHint {locked}")).await;
                call.done()
            }
            Err(reply) => reply,
        },
        "Terminate" => {
            record(served, format!("Terminate {id}")).await;
            call.done()
        }
        "SetBrightness" => match call.args::<(String, String, u32)>() {
            Ok((subsystem, name, brightness)) => {
                record(
                    served,
                    format!("SetBrightness {subsystem} {name} {brightness}"),
                )
                .await;
                set_brightness(served, call, &subsystem, &name, brightness).await
            }
            Err(reply) => reply,
        },
        _ => call.unknown(),
    }
}

/// What logind and the kernel do for `SetBrightness`: the test's refusals and hangs first, then
/// the attribute is written and the class sends its uevent.
async fn set_brightness(
    served: &Served<Model>,
    call: &Call,
    subsystem: &str,
    name: &str,
    brightness: u32,
) -> Reply {
    let (hang, refuse, slow, sysfs, leds) = served
        .change(|model| {
            let take = |counter: &mut u32| match counter.checked_sub(1) {
                Some(left) => {
                    *counter = left;
                    true
                }
                None => false,
            };
            (
                take(&mut model.hangs),
                take(&mut model.refusals),
                take(&mut model.slows).then_some(model.slow_by),
                model.sysfs.clone(),
                model.leds.clone(),
            )
        })
        .await;
    if hang {
        std::future::pending::<()>().await;
    }
    if let Some(delay) = slow {
        tokio::time::sleep(delay).await;
    }
    if refuse {
        return call.fail(
            "org.freedesktop.DBus.Error.AccessDenied",
            "Session is not in foreground, refusing.",
        );
    }
    match sysfs {
        Some(sysfs) if subsystem == "backlight" => match sysfs.write(name, brightness) {
            Ok(()) => {
                // the kernel sends it whether or not anyone listens
                if let Err(error) = sysfs.uevent("change", name, "backlight") {
                    debug!(%error, "no shell is listening for uevents");
                }
                call.done()
            }
            Err(error) => call.fail(bus::FAILED, format!("writing {name}: {error}")),
        },
        _ => match leds {
            Some(leds) if subsystem == "leds" => match leds.write(name, brightness) {
                Ok(()) => call.done(),
                Err(error) => call.fail(bus::FAILED, format!("writing {name}: {error}")),
            },
            _ => call.done(),
        },
    }
}

async fn call(served: Arc<Served<Model>>, call: Call) -> Reply {
    if call.interface == SESSION {
        return session_call(&served, &call).await;
    }
    if call.interface != MANAGER {
        return call.unknown();
    }
    if call.member.starts_with("Can") {
        let delay = served.read(|model| model.can_by);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }
    let answer =
        |pick: fn(&Scenario) -> Answer| call.ok(&served.read(|model| pick(&model.scenario)).text());
    match call.member.as_str() {
        "CanPowerOff" => {
            served.change(|model| model.reads += 1).await;
            answer(|scenario| scenario.can_power_off)
        }
        "CanReboot" => answer(|scenario| scenario.can_reboot),
        "CanSuspend" => answer(|scenario| scenario.can_suspend),
        "CanHibernate" => answer(|scenario| scenario.can_hibernate),
        "GetSessionByPID" if served.read(|model| model.outside) => match call.args::<(u32,)>() {
            Ok((pid,)) => call.fail(
                NO_SESSION_FOR_PID,
                format!("PID {pid} does not belong to any known session"),
            ),
            Err(reply) => reply,
        },
        "GetSessionByPID" | "GetSession" => call.ok(&bus::object_path(SESSION_PATH)),
        "GetUser" => {
            note(&served, "GetUser").await;
            call.ok(&bus::object_path(USER_PATH))
        }
        "Inhibit" => match call.args::<(String, String, String, String)>() {
            Ok((what, who, why, mode)) => match inhibit(&served, &what, &who, &why, &mode).await {
                Some(fd) => call.ok(&fd),
                None => call.fail(bus::FAILED, "no descriptor for the inhibitor"),
            },
            Err(reply) => reply,
        },
        "ListInhibitors" => {
            served.change(|model| model.listings += 1).await;
            let listed: Vec<(String, String, String, String, u32, u32)> = served.read(|model| {
                model
                    .holders
                    .borrow()
                    .iter()
                    .filter(|holder| holder.mode != "hidden")
                    .map(|holder| {
                        (
                            holder.what.clone(),
                            holder.who.clone(),
                            holder.why.clone(),
                            holder.mode.clone(),
                            holder.uid,
                            1,
                        )
                    })
                    .collect()
            });
            call.ok(&listed)
        }
        "LockSession" | "UnlockSession" => match call.args::<(String,)>() {
            Ok((id,)) if SESSION_IDS.contains(&id.as_str()) => {
                let lock = call.member == "LockSession";
                note(&served, format!("{} {id}", call.member)).await;
                session_signal(&served, if lock { "Lock" } else { "Unlock" }).await;
                call.done()
            }
            Ok((id,)) => call.fail(NO_SESSION, format!("no session {id}")),
            Err(reply) => reply,
        },
        "LockSessions" | "UnlockSessions" => {
            let lock = call.member == "LockSessions";
            note(&served, call.member.clone()).await;
            session_signal(&served, if lock { "Lock" } else { "Unlock" }).await;
            call.done()
        }
        "PowerOff" | "Reboot" | "Suspend" | "Hibernate" => match call.args::<(bool,)>() {
            Ok((interactive,)) => {
                info!(action = call.member, interactive, "logind: does nothing");
                record(
                    &served,
                    format!("{} interactive={interactive}", call.member),
                )
                .await;
                if call.member == "PowerOff" && served.read(|model| model.hangs_on_power_off) {
                    std::future::pending::<()>().await;
                }
                call.done()
            }
            Err(reply) => reply,
        },
        _ => call.unknown(),
    }
}

#[cfg(test)]
mod tests {
    use atria_test_support::PrivateBus;

    use super::*;

    #[tokio::test]
    async fn set_brightness_writes_the_file_and_answers_when_nobody_listens_for_the_uevent() {
        let bus = PrivateBus::start();
        let dir = tempfile::tempdir().unwrap();
        let sysfs = Sysfs::at(dir.path().join("backlight"), dir.path().join("none.sock")).unwrap();
        sysfs.reset().unwrap();
        sysfs.create("panel", "raw", 200, 400).unwrap();
        let (logind, mut lines) = Logind::start(&bus.address, Logind::permissive())
            .await
            .unwrap();
        logind.writes_brightness_to(sysfs).await;

        let client = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        client
            .call_method(
                Some(LOGIND),
                AUTO_PATH,
                Some(SESSION),
                "SetBrightness",
                &("backlight", "panel", 120_u32),
            )
            .await
            .unwrap();
        let written = std::fs::read_to_string(dir.path().join("backlight/panel/brightness"));
        assert_eq!(written.unwrap(), "120\n");
        assert_eq!(
            lines.recv().await.as_deref(),
            Some("SetBrightness backlight panel 120")
        );
    }
}
