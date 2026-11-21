//! The kit against a small actor and a small view.

use atria_core::actor::{ActionType, Actor, Ctx, DemandOf, Handlers, Work};
use atria_core::definition::{Event, GlobalDef, Project, Value, View};
use atria_core::{Availability, Recover, Recovery, UnavailableReason};
use atria_test_support::{PATIENCE, Properties, Running, until};
use tokio::sync::watch;
use tokio::task::LocalSet;

/// A backend that is there or isn't.
#[derive(Debug, thiserror::Error)]
#[error("the backend is gone")]
struct Gone;

impl Recover for Gone {
    fn recovery(&self) -> Recovery {
        Recovery::Unavailable
    }
}

struct Counter;

/// Counts one up, and says so when `told`.
struct Bump {
    told: bool,
}

impl ActionType for Bump {
    // sent while the service starts
    const WAITS: bool = true;
}

/// The count went up.
#[derive(Debug, Event)]
struct Bumped {
    /// The count now.
    count: u32,
}

impl Counter {
    fn bump(&mut self, Bump { told }: Bump, ctx: &mut Ctx<Self>) {
        ctx.update(|count| *count += 1);
        if told {
            ctx.emit(Bumped {
                count: *ctx.published(),
            });
        }
    }
}

impl Actor for Counter {
    const NAME: &'static str = "counter";
    /// Whether the backend is missing.
    type Config = bool;
    type State = u32;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Lane = ();
    type Error = Gone;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::bump);
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "a real backend is connected here"
    )]
    async fn start(missing: &bool, ctx: &mut Ctx<Self>) -> Result<Self, Gone> {
        if *missing {
            return Err(Gone);
        }
        ctx.publish(7);
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[tokio::test(start_paused = true)]
async fn an_actor_reaches_available_and_publishes_its_state() {
    LocalSet::new()
        .run_until(async {
            let mut running = Running::<Counter>::start(false);
            running.until_available().await;
            let state = until(&mut running.snapshot, |snapshot| *snapshot.value == 7).await;
            assert_eq!(*state.value, 7);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn events_come_by_type_and_none_is_checked_once_the_actor_settled() {
    LocalSet::new()
        .run_until(async {
            let mut running = Running::<Counter>::start(false);
            running.mailbox.act(Bump { told: false });
            running.no_event().await;
            assert_eq!(
                *running.snapshot.borrow().value,
                8,
                "settled: the action was handled"
            );
            running.mailbox.act(Bump { told: true });
            assert_eq!(running.event::<Bumped>().await.count, 9);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "an unexpected event")]
async fn an_event_fails_the_check_that_none_came() {
    LocalSet::new()
        .run_until(async {
            let mut running = Running::<Counter>::start(false);
            running.mailbox.act(Bump { told: true });
            running.no_event().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_missing_backend_is_unavailable() {
    LocalSet::new()
        .run_until(async {
            let mut running = Running::<Counter>::start(true);
            let availability = running.until_unavailable().await;
            assert_eq!(availability.reason(), Some(UnavailableReason::NotRunning));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "the value never matched")]
async fn a_value_that_never_matches_fails_after_the_patience() {
    let (_sender, mut receiver) = watch::channel(1_u32);
    until(&mut receiver, |value| *value == 2).await;
}

#[tokio::test(start_paused = true)]
async fn a_change_wakes_the_wait() {
    let (sender, mut receiver) = watch::channel(Availability::Starting);
    let waiting = until(&mut receiver, |value| *value == Availability::Available);
    let change = async {
        tokio::time::sleep(PATIENCE / 2).await;
        sender.send(Availability::Available).unwrap();
    };
    let (value, ()) = tokio::join!(waiting, change);
    assert_eq!(value, Availability::Available);
}

/// A counter's view.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "Counted")]
struct CountedView {
    /// The count.
    count: u32,
}

impl Project<u32> for CountedView {
    fn project(state: &u32, (): &()) -> Self {
        Self { count: *state }
    }
}

#[test]
fn a_view_shows_its_properties_by_name() {
    let global = GlobalDef::new::<CountedView, u32>();
    let shown = Properties::of(&global, Some(&5_u32));
    assert_eq!(shown.get("count"), Some(&Value::Number(5.0)));
    assert_eq!(shown.names().collect::<Vec<_>>(), ["count"]);
    assert_eq!(
        Properties::of(&global, None).get("count"),
        Some(&Value::Number(0.0)),
        "the default before a state"
    );
    assert_eq!(shown.get("missing"), None);
}
