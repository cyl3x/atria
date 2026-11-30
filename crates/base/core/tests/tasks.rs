//! Tasks, and calls that carry their action's attempt, on a running actor: what a task ends shows
//! after the state that caused it, a task ends with its run, and neither it nor its `with`
//! closures hold up an action. The service is written as a new service is, with a `Surface`.

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::future::{Future, ready};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use atria_core::actor::{ActorRef, Ctx, Done, Failure, Need, Needs, Service, Surface};
    use atria_core::definition::{
        Action, AttemptKey, AttemptStatus, AttemptValue, Failed, View, failure_reason,
    };
    use atria_core::runtime::{Attempts, Began, BoxedAction, Local};
    use atria_core::{Availability, Recover, Recovery, service_metrics};
    use tokio::sync::watch;
    use tokio::task::LocalSet;
    use tokio::time::timeout;

    /// Why a call of the probe failed.
    #[failure_reason(not_found = "What the probe is asked for isn't there.")]
    enum ProbeFailureReason {
        /// The probe is full.
        Full,
    }

    #[derive(Debug, thiserror::Error)]
    #[error("the backend broke")]
    struct Broke;

    impl Recover for Broke {
        fn recovery(&self) -> Recovery {
            Recovery::Retry
        }
    }

    /// What the probe shows.
    #[derive(Debug, Clone, Default, PartialEq, View)]
    #[view(global = "TaskProbe")]
    struct ProbeState {
        /// What happened.
        count: u32,
        /// Shown by a window.
        #[view(watched)]
        seen: u32,
        /// Shown by a window that wants it fresh.
        #[view(rate = "1s")]
        tick: u32,
    }

    /// Waits for `open`, then ends.
    #[derive(Action)]
    #[action(command, target = id, attempt)]
    struct Join {
        /// The lane.
        id: String,
    }

    /// Waits for `open` once, whatever the key.
    #[derive(Action)]
    #[action(command, repeat)]
    struct Once;

    /// Opens, and counts.
    #[derive(Action)]
    #[action(command)]
    struct Open;

    /// Waits for ever.
    #[derive(Action)]
    #[action(command, target = id, attempt)]
    struct Hold {
        /// The lane.
        id: String,
    }

    /// A task that makes the actor work many times over.
    #[derive(Action)]
    #[action(command)]
    struct Spin;

    /// An action that logs.
    #[derive(Action)]
    #[action(command, repeat)]
    struct Ping;

    /// A call whose result ends the attempt.
    #[derive(Action)]
    #[action(command, target = id, attempt)]
    struct Fetch {
        /// The item.
        id: String,
    }

    /// A call whose result says no.
    #[derive(Action)]
    #[action(command, target = id, attempt)]
    struct FetchBad {
        /// The item.
        id: String,
    }

    /// Fails the run.
    #[derive(Action)]
    #[action(command)]
    struct Boom;

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct Probe {
        open: bool,
        log: Log,
    }

    impl Probe {
        fn note(&self, what: &'static str) {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(what);
        }

        fn join(&mut self, join: Join, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.task_in(
                join.id,
                async |actor: ActorRef<Self>| -> Done<ProbeFailureReason> {
                    actor.until(|probe: &Self| probe.open.then_some(())).await;
                    Ok(())
                },
            );
            Ok(())
        }

        fn once(&mut self, _: Once, ctx: &mut Ctx<Self>) {
            ctx.task_once("once", async |actor: ActorRef<Self>| {
                actor.until(|probe: &Self| probe.open.then_some(())).await;
                actor
                    .with(|probe: &mut Self, _| {
                        probe.note("once");
                        Ok(())
                    })
                    .await;
            });
        }

        fn open(&mut self, _: Open, ctx: &mut Ctx<Self>) {
            self.open = true;
            ctx.update(|state| state.count += 1);
        }

        fn hold(&mut self, hold: Hold, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            drop(hold);
            ctx.task(async |actor: ActorRef<Self>| -> Done<ProbeFailureReason> {
                actor.until(|_: &Self| None::<()>).await;
                Ok(())
            });
            Ok(())
        }

        fn spin(&mut self, _: Spin, ctx: &mut Ctx<Self>) {
            ctx.task(async |actor: ActorRef<Self>| {
                for _ in 0..200 {
                    actor
                        .with(|probe: &mut Self, _| {
                            probe.note("w");
                            Ok(())
                        })
                        .await;
                }
            });
        }

        fn ping(&mut self, _: Ping, _ctx: &mut Ctx<Self>) {
            self.note("a");
        }

        fn fetch(&mut self, _: Fetch, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.spawn(async { 7_u32 }, Self::fetched);
            Ok(())
        }

        fn fetch_bad(&mut self, _: FetchBad, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.spawn(async { 7_u32 }, Self::refused);
            Ok(())
        }

        fn fetched(&mut self, count: u32, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.update(|state| state.count += count);
            Ok(())
        }

        fn refused(&mut self, _: u32, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.update(|state| state.count += 1000);
            Err(Failure::new(ProbeFailureReason::Full, "no room"))
        }

        fn boom(&mut self, _: Boom, _ctx: &mut Ctx<Self>) -> Result<(), Broke> {
            Err(Broke)
        }
    }

    impl Service for Probe {
        const NAME: &'static str = "task-probe";
        type Config = Log;
        type State = ProbeState;
        type Error = Broke;
        type View = ProbeState;

        fn surface(surface: &mut Surface<Self>) {
            surface
                .global::<ProbeState>()
                .failure::<ProbeFailureReason>()
                .action(Self::join)
                .action(Self::once)
                .action(Self::open)
                .action(Self::hold)
                .action(Self::spin)
                .action(Self::ping)
                .action(Self::fetch)
                .action(Self::fetch_bad)
                .action(Self::boom);
        }

        fn start(log: &Log, _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Broke>> {
            ready(Ok(Self {
                open: false,
                log: Arc::clone(log),
            }))
        }
    }

    fn key() -> AttemptKey {
        AttemptKey::new("TaskProbe", "act", [])
    }

    type Slot = Arc<Mutex<Option<watch::Receiver<atria_core::actor::SnapshotOf<Probe>>>>>;

    struct Rig {
        local: Local<Probe>,
        attempts: Arc<Attempts>,
        wakes: Arc<AtomicUsize>,
        /// What the state was at each wake.
        states: Arc<Mutex<Vec<u32>>>,
        log: Log,
    }

    impl Rig {
        async fn start() -> Self {
            let wakes = Arc::new(AtomicUsize::new(0));
            let states = Arc::new(Mutex::new(Vec::new()));
            let slot: Slot = Arc::default();
            let attempts = Attempts::new(Duration::from_secs(10), {
                let (wakes, states, slot) =
                    (Arc::clone(&wakes), Arc::clone(&states), Arc::clone(&slot));
                Arc::new(move || {
                    wakes.fetch_add(1, Ordering::SeqCst);
                    if let Some(snapshot) = &*slot.lock().unwrap_or_else(PoisonError::into_inner) {
                        let count = snapshot.borrow().value.count;
                        states
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(count);
                    }
                })
            });
            let log = Log::default();
            let local = Local::<Probe>::start_with(Arc::clone(&log), Arc::clone(&attempts));
            *slot.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(local.spawned.snapshot.clone());
            let mut rig = Self {
                local,
                attempts,
                wakes,
                states,
                log,
            };
            let availability = &mut rig.local.spawned.availability;
            timeout(
                Duration::from_secs(10),
                availability.wait_for(|availability| *availability == Availability::Available),
            )
            .await
            .unwrap()
            .unwrap();
            rig
        }

        /// A window's call: begins the attempt and sends the action with it.
        fn call(&self, action: impl atria_core::actor::ActionType, wanted: u64) {
            let began = self.attempts.begin(&key(), wanted, false, true);
            let (Began::Started(call) | Began::Replaced(call)) = began else {
                panic!("joined");
            };
            self.local
                .spawned
                .mailbox
                .send(BoxedAction::new(action).with_call(call));
        }

        async fn settled(&self) {
            self.local.spawned.mailbox.settled().await;
        }

        fn read(&self) -> AttemptValue {
            self.attempts.read(&key())
        }

        /// Waits until the attempt is no longer under way.
        async fn ended(&self) -> AttemptValue {
            timeout(Duration::from_secs(10), async {
                while self.read().status == AttemptStatus::Busy {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            self.read()
        }

        fn log(&self) -> Vec<&'static str> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        fn states(&self) -> Vec<u32> {
            self.states
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    async fn local<F: Future>(test: F) -> F::Output {
        LocalSet::new().run_until(test).await
    }

    #[tokio::test]
    async fn a_task_ends_its_attempt_after_the_state_that_let_it_end() {
        local(async {
            let rig = Rig::start().await;
            rig.attempts.set_watched(&[key()]);
            rig.call(Join { id: "a".into() }, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::BUSY, "the task waits for `open`");
            assert_eq!(rig.wakes.load(Ordering::SeqCst), 0);
            rig.local.spawned.mailbox.act(Open);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::DONE);
            assert_eq!(rig.wakes.load(Ordering::SeqCst), 1, "one wake, for the end");
            assert_eq!(
                rig.states(),
                [1],
                "the state `open` caused was published when the UI was told"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_task_that_never_ends_fails_its_attempt_with_the_run() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Hold { id: "a".into() }, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::BUSY);
            let attempts = Arc::clone(&rig.attempts);
            rig.local.shutdown().await;
            assert_eq!(attempts.read(&key()).status, AttemptStatus::Failed);
        })
        .await;
    }

    #[tokio::test]
    async fn a_task_ends_with_its_run() {
        local(async {
            let mut rig = Rig::start().await;
            rig.call(Hold { id: "a".into() }, 0);
            rig.settled().await;
            rig.local.spawned.mailbox.act(Boom);
            timeout(Duration::from_secs(10), async {
                while rig.read().status != AttemptStatus::Failed {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let failed = rig.read().failed.unwrap();
            assert_eq!(failed.reason, "unavailable");
            let availability = &mut rig.local.spawned.availability;
            timeout(
                Duration::from_secs(10),
                availability.wait_for(|availability| *availability == Availability::Available),
            )
            .await
            .unwrap()
            .unwrap();
            // the new run starts without the task: opening ends nothing
            rig.local.spawned.mailbox.act(Open);
            rig.settled().await;
            assert_eq!(
                rig.read().status,
                AttemptStatus::Failed,
                "still the old end"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_task_once_started_is_not_started_again() {
        local(async {
            let rig = Rig::start().await;
            rig.local.spawned.mailbox.act(Once);
            rig.local.spawned.mailbox.act(Once);
            rig.settled().await;
            rig.local.spawned.mailbox.act(Open);
            rig.settled().await;
            assert_eq!(rig.log(), ["once"], "the second one never ran");
            rig.local.spawned.mailbox.act(Once);
            rig.settled().await;
            assert_eq!(
                rig.log(),
                ["once", "once"],
                "one that ended can start again"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[test]
    fn a_view_field_is_needed_as_nothing_shown_or_every_so_often() {
        let none = Needs::<Probe>::default();
        assert_eq!((none.seen(), none.tick()), (Need::No, Need::No));
        let shown = none.showing(ProbeState::SEEN);
        assert_eq!(shown.seen(), Need::Shown);
        let often = shown.showing_every(ProbeState::TICK, Duration::from_secs(2));
        assert_eq!(often.tick(), Need::Every(Duration::from_secs(2)));
        assert!(often.tick().is_wanted() && !Need::No.is_wanted());
    }

    #[test]
    fn a_task_once_is_there_while_it_runs() {
        let mut ctx = Ctx::<Probe>::detached();
        assert!(!ctx.has_task("once"));
        ctx.task_once("once", async |_: ActorRef<Probe>| {});
        assert!(ctx.has_task("once"));
        assert!(!ctx.has_task("other"));
    }

    #[tokio::test]
    async fn a_busy_task_doesnt_starve_an_action() {
        local(async {
            let rig = Rig::start().await;
            rig.local.spawned.mailbox.act(Spin);
            rig.local.spawned.mailbox.act(Ping);
            rig.settled().await;
            let log = rig.log();
            assert_eq!(log.iter().filter(|what| **what == "w").count(), 200);
            let ping = log.iter().position(|what| *what == "a").unwrap();
            assert!(
                ping < 100,
                "the action ran after {ping} of the task's 200 turns, not after them all"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_call_carries_the_attempt_and_ends_it_after_its_state() {
        local(async {
            let rig = Rig::start().await;
            rig.attempts.set_watched(&[key()]);
            rig.call(Fetch { id: "a".into() }, 0);
            assert_eq!(rig.ended().await, AttemptValue::DONE);
            assert_eq!(rig.wakes.load(Ordering::SeqCst), 1);
            assert_eq!(
                rig.states(),
                [7],
                "the state the result caused was published"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_calls_refusal_fails_the_attempt_it_carries() {
        local(async {
            let rig = Rig::start().await;
            rig.attempts.set_watched(&[key()]);
            rig.call(FetchBad { id: "a".into() }, 0);
            assert_eq!(
                rig.ended().await,
                AttemptValue::failed(Failed {
                    reason: "full".into(),
                    detail: "no room".into()
                })
            );
            assert_eq!(rig.states(), [1000]);
            rig.local.shutdown().await;
        })
        .await;
    }

    /// A service of its own, so that its row in `msg stats` is no other test's.
    struct Lister;

    impl Lister {
        fn hold(&mut self, _: Hold, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.task_in(
                "lane",
                async |actor: ActorRef<Self>| -> Done<ProbeFailureReason> {
                    actor.until(|_: &Self| None::<()>).await;
                    Ok(())
                },
            );
            Ok(())
        }
    }

    impl Service for Lister {
        const NAME: &'static str = "task-lister";
        type Config = ();
        type State = ProbeState;
        type Error = Infallible;
        type View = ProbeState;

        fn surface(surface: &mut Surface<Self>) {
            surface
                .global::<ProbeState>()
                .failure::<ProbeFailureReason>()
                .action(Self::hold);
        }

        fn start((): &(), _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
            ready(Ok(Self))
        }
    }

    #[tokio::test]
    async fn msg_stats_lists_the_tasks_that_run() {
        local(async {
            let mut local = Local::<Lister>::start(());
            timeout(
                Duration::from_secs(10),
                local
                    .spawned
                    .availability
                    .wait_for(|availability| *availability == Availability::Available),
            )
            .await
            .unwrap()
            .unwrap();
            let tasks = || {
                service_metrics()
                    .into_iter()
                    .find(|row| row.name == "task-lister")
                    .map(|row| row.work)
                    .unwrap_or_default()
            };
            assert!(tasks().is_empty(), "nothing at rest");
            local.spawned.mailbox.act(Hold { id: "a".into() });
            local.spawned.mailbox.settled().await;
            let listed = tasks();
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(listed[0].item, "task Hold[\"lane\"]");
            assert_eq!(listed[0].state, "running");
            local.shutdown().await;
        })
        .await;
    }
}
