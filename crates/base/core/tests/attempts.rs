//! How an action's attempt ends from the actor's side: a handler that returns, refuses, keeps
//! the try for later or fails the run, a service that restarts, and a query that fails. The
//! table is read the way a window reads it.

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use atria_core::actor::{
        ActionKind, ActionType, Actor, Attempt, Ctx, DemandOf, Done, Failure, Handlers, Work,
    };
    use atria_core::definition::{
        AttemptKey, AttemptStatus, AttemptValue, Declarations, Failed, FailureReason, Shape,
        failure_reason,
    };
    use atria_core::runtime::{Attempts, Began, BoxedAction, Call, Local};
    use atria_core::{Availability, Recover, Recovery};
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

    macro_rules! actions {
    ($($name:ident),*) => {$(
        struct $name;
        impl ActionType for $name {
            const KIND: ActionKind = ActionKind::Command { repeat: false };
            const WAITS: bool = true;
        }
    )*};
}

    actions!(
        Work_, Refuse, Boom, Park, Forget, Drop_, Twice, Settle, Ending, Quiet, Convert
    );

    struct Probe {
        parked: Option<Attempt<ProbeFailureReason>>,
    }

    impl Probe {
        /// Publishes the state, then says it worked.
        fn work(&mut self, _: Work_, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.update(|state| *state += 1);
            Ok(())
        }

        fn refuse(&mut self, _: Refuse, _ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            Err(Failure::new(ProbeFailureReason::NotFound, "no such thing"))
        }

        fn boom(&mut self, _: Boom, _ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason, Broke> {
            Err(Broke)?;
            Ok(())
        }

        fn park(&mut self, _: Park, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            self.parked = Some(ctx.attempt());
            Ok(())
        }

        fn forget(&mut self, _: Forget, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            drop(ctx.attempt::<ProbeFailureReason>());
            Ok(())
        }

        /// Drops the try after changing the state, so the order of the two shows.
        fn drop_(&mut self, _: Drop_, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            ctx.update(|state| *state += 100);
            drop(ctx.attempt::<ProbeFailureReason>());
            Ok(())
        }

        fn twice(&mut self, _: Twice, ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason> {
            self.parked = Some(ctx.attempt());
            drop(ctx.attempt::<ProbeFailureReason>());
            Ok(())
        }

        fn settle(&mut self, _: Settle, ctx: &mut Ctx<Self>) {
            ctx.update(|state| *state += 10);
            if let Some(pending) = self.parked.take() {
                pending.done();
            }
        }

        /// Ends the kept attempt from a result that says no.
        fn ending(&mut self, _: Ending, _ctx: &mut Ctx<Self>) {
            if let Some(attempt) = self.parked.take() {
                attempt.end(Err(Failure::new(ProbeFailureReason::NotFound, "gone")));
            }
        }

        fn quiet(&mut self, _: Quiet, _ctx: &mut Ctx<Self>) {}

        /// `?` on the service's own error and a failure in one handler.
        fn convert(&mut self, _: Convert, _ctx: &mut Ctx<Self>) -> Done<ProbeFailureReason, Broke> {
            let ok: Result<(), Broke> = Ok(());
            ok?;
            Err(Failure::new(ProbeFailureReason::Invalid, "refused"))?;
            Ok(())
        }
    }

    impl Actor for Probe {
        const NAME: &'static str = "attempt-probe";
        type Config = ();
        type State = u32;
        type Wants = ();
        type Query = ();
        type Answer = ();
        type Lane = ();
        type Error = Broke;

        fn handlers(handlers: &mut Handlers<Self>) {
            handlers
                .action::<Work_, _, _>(Self::work)
                .action::<Refuse, _, _>(Self::refuse)
                .action::<Boom, _, _>(Self::boom)
                .action::<Park, _, _>(Self::park)
                .action::<Forget, _, _>(Self::forget)
                .action::<Drop_, _, _>(Self::drop_)
                .action::<Twice, _, _>(Self::twice)
                .action::<Settle, _, _>(Self::settle)
                .action::<Ending, _, _>(Self::ending)
                .action::<Quiet, _, _>(Self::quiet)
                .action::<Convert, _, _>(Self::convert);
        }

        fn start((): &(), _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Broke>> {
            std::future::ready(Ok(Self { parked: None }))
        }

        fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
            Work::new()
        }
    }

    fn key() -> AttemptKey {
        AttemptKey::new("Probe", "act", [])
    }

    type Slot = Arc<Mutex<Option<watch::Receiver<atria_core::actor::SnapshotOf<Probe>>>>>;

    struct Rig {
        local: Local<Probe>,
        attempts: Arc<Attempts>,
        wakes: Arc<AtomicUsize>,
        /// What the state was at each wake.
        states: Arc<Mutex<Vec<u32>>>,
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
                        let state: u32 = *snapshot.borrow().value;
                        states
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(state);
                    }
                })
            });
            let local = Local::<Probe>::start_with((), Arc::clone(&attempts));
            *slot.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(local.spawned.snapshot.clone());
            let mut rig = Self {
                local,
                attempts,
                wakes,
                states,
            };
            rig.until_available().await;
            rig
        }

        async fn until_available(&mut self) {
            let availability = &mut self.local.spawned.availability;
            timeout(
                Duration::from_secs(10),
                availability.wait_for(|availability| *availability == Availability::Available),
            )
            .await
            .unwrap()
            .unwrap();
        }

        /// A window's call: begins the attempt and sends the action with it.
        fn call(&self, action: impl ActionType, wanted: u64) -> Call {
            let began = self.attempts.begin(&key(), wanted, false, true);
            let (Began::Started(call) | Began::Replaced(call)) = began else {
                panic!("joined");
            };
            self.local
                .spawned
                .mailbox
                .send(BoxedAction::new(action).with_call(call.clone()));
            call
        }

        async fn settled(&self) {
            self.local.spawned.mailbox.settled().await;
        }

        fn read(&self) -> AttemptValue {
            self.attempts.read(&key())
        }
    }

    async fn local<F: Future>(test: F) -> F::Output {
        LocalSet::new().run_until(test).await
    }

    #[test]
    fn a_failure_reason_starts_with_the_shared_variants_and_their_docs() {
        assert_eq!(
            ProbeFailureReason::VARIANTS,
            [
                "failed",
                "unavailable",
                "not-found",
                "not-allowed",
                "timed-out",
                "invalid",
                "full"
            ]
        );
        assert_eq!(ProbeFailureReason::default(), ProbeFailureReason::Failed);
        let mut declarations = Declarations::default();
        ProbeFailureReason::declare(&mut declarations);
        let text = declarations.texts().join("\n");
        assert!(text.contains("It didn't end in time."), "{text}");
        assert!(
            text.contains("What the probe is asked for isn't there."),
            "the service's own word: {text}"
        );
        assert!(!text.contains("What the call names isn't there."), "{text}");
    }

    #[tokio::test]
    async fn a_done_handler_ends_its_attempt_done() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Work_, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::DONE);
            rig.call(Quiet, 1);
            rig.settled().await;
            assert_eq!(
                rig.read(),
                AttemptValue::DONE,
                "a plain handler ends it when it returns"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_refusal_fails_the_attempt_and_keeps_the_run() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Refuse, 0);
            rig.settled().await;
            assert_eq!(
                rig.read(),
                AttemptValue::failed(Failed {
                    reason: "not-found".into(),
                    detail: "no such thing".into()
                })
            );
            rig.call(Work_, 1);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::DONE, "the run went on");
            assert_eq!(
                rig.local.spawned.availability.borrow().clone(),
                Availability::Available,
                "no restart"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_run_error_fails_the_attempt_unavailable_and_restarts() {
        local(async {
            let mut rig = Rig::start().await;
            rig.call(Boom, 0);
            let value = rig.read();
            timeout(Duration::from_secs(10), async {
                loop {
                    if rig.read().status == AttemptStatus::Failed {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let failed = rig.read().failed.unwrap();
            assert_eq!(failed.reason, "unavailable");
            assert!(
                failed.detail.contains("the backend broke"),
                "{failed:?} after {value:?}"
            );
            rig.until_available().await;
            rig.call(Work_, 1);
            rig.settled().await;
            assert_eq!(
                rig.read(),
                AttemptValue::DONE,
                "the restarted service takes the next call"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_pending_that_is_dropped_fails_visibly() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Forget, 0);
            rig.settled().await;
            let failed = rig.read().failed.unwrap();
            assert_eq!(failed.reason, "failed");
            assert_eq!(failed.detail, "the service stopped following it");
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_dropped_pending_ends_after_the_state_of_its_turn() {
        local(async {
            let rig = Rig::start().await;
            rig.attempts.set_watched(&[key()]);
            rig.call(Drop_, 0);
            rig.settled().await;
            assert_eq!(rig.read().failed.unwrap().reason, "failed");
            assert_eq!(
                *rig.states.lock().unwrap_or_else(PoisonError::into_inner),
                [100],
                "the state the handler changed was published when the UI was told"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[cfg(debug_assertions)]
    #[tokio::test]
    async fn a_second_pending_in_one_handler_stops_a_debug_run() {
        local(async {
            let mut rig = Rig::start().await;
            rig.call(Twice, 0);
            timeout(Duration::from_secs(10), async {
                while rig.read().status != AttemptStatus::Failed {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(rig.read().failed.unwrap().reason, "unavailable");
            rig.until_available().await;
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_pending_kept_in_state_ends_when_a_later_action_settles_it() {
        local(async {
            let rig = Rig::start().await;
            rig.attempts.set_watched(&[key()]);
            rig.call(Park, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::BUSY, "parked, so it goes on");
            assert_eq!(rig.wakes.load(Ordering::SeqCst), 0);
            rig.local.spawned.mailbox.act(Settle);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::DONE);
            assert_eq!(rig.wakes.load(Ordering::SeqCst), 1);
            assert_eq!(
                *rig.states.lock().unwrap_or_else(PoisonError::into_inner),
                [10],
                "the state it caused was published when the UI was told"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_kept_attempt_ends_as_its_result_says() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Park, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::BUSY);
            rig.local.spawned.mailbox.act(Ending);
            rig.settled().await;
            assert_eq!(
                rig.read(),
                AttemptValue::failed(Failed {
                    reason: "not-found".into(),
                    detail: "gone".into(),
                })
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn an_attempt_ends_after_the_state_it_caused_is_published() {
        local(async {
            let rig = Rig::start().await;
            rig.attempts.set_watched(&[key()]);
            rig.call(Work_, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::DONE);
            assert_eq!(rig.wakes.load(Ordering::SeqCst), 1, "one wake, for the end");
            assert_eq!(
                *rig.states.lock().unwrap_or_else(PoisonError::into_inner),
                [1],
                "the state was published when the UI was told"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_service_restarting_mid_try_fails_it_unavailable() {
        local(async {
            let mut rig = Rig::start().await;
            rig.call(Park, 0);
            rig.settled().await;
            assert_eq!(rig.read(), AttemptValue::BUSY);
            rig.local.spawned.mailbox.act(Boom);
            timeout(Duration::from_secs(10), async {
                while rig.read().status != AttemptStatus::Failed {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert_eq!(rig.read().failed.unwrap().reason, "unavailable");
            rig.until_available().await;
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_stale_pending_cannot_clobber_a_newer_call() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Park, 0);
            rig.settled().await;
            // a newer call with another wanted value replaces the parked one, and ends failed
            rig.call(Refuse, 1);
            rig.settled().await;
            assert_eq!(rig.read().failed.unwrap().reason, "not-found");
            rig.local.spawned.mailbox.act(Settle);
            rig.settled().await;
            assert_eq!(
                rig.read().failed.unwrap().reason,
                "not-found",
                "the parked call's end is stale"
            );
            rig.local.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn the_service_error_and_a_failure_meet_in_one_return_type() {
        local(async {
            let rig = Rig::start().await;
            rig.call(Convert, 0);
            rig.settled().await;
            assert_eq!(rig.read().failed.unwrap().reason, "invalid");
            rig.local.shutdown().await;
        })
        .await;
    }
}
