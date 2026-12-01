//! A shell with a service of its own: a counter on atria's actor runtime, registered with the
//! shell's builder. Two parts:
//!
//! - [`Counter`], the service: it owns the count and handles the `bump` action;
//! - [`CounterView`], what a config sees of it: `ui/counter.slint`, the global a config imports,
//!   is generated from it.

use std::convert::Infallible;
use std::future::{Future, ready};

use atria::{Shell, ShellBuilder};
use atria_core::actor::{Ctx, Service, Surface};
use atria_core::definition::{Action, Project, View};

/// What the counter publishes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CounterState {
    /// How often `bump` ran.
    pub count: u32,
}

/// A count that grows by one with each `bump`.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "Counter")]
pub struct CounterView {
    /// How often `bump` was called since the shell started.
    pub count: i32,
}

impl Project<CounterState> for CounterView {
    fn project(state: &CounterState, (): &()) -> Self {
        Self {
            count: i32::try_from(state.count).unwrap_or(i32::MAX),
        }
    }
}

/// Adds one to `count`.
#[derive(Debug, Action)]
#[action(command)]
pub struct Bump;

/// The counter service. It has no backend, so it never fails; it runs while a window reads
/// `Counter` or calls `bump`.
#[derive(Debug)]
pub struct Counter {
    count: u32,
}

impl Service for Counter {
    const NAME: &'static str = "counter";
    type Config = ();
    type State = CounterState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface.global::<CounterView>().action(Self::bump);
    }

    fn start((): &(), ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(CounterState::default());
        ready(Ok(Self { count: 0 }))
    }
}

impl Counter {
    fn bump(&mut self, _: Bump, ctx: &mut Ctx<Self>) {
        self.count = self.count.saturating_add(1);
        ctx.publish(CounterState { count: self.count });
    }
}

/// A builder with the built-in services and the counter registered.
#[must_use]
pub fn builder() -> ShellBuilder {
    Shell::builder().service::<Counter>(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::Needs;
    use atria_core::definition::{Service as _, check_generated};
    use atria_test_support::{Running, until};
    use tokio::task::LocalSet;

    use super::*;

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Counter::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[tokio::test]
    async fn a_bump_is_a_plain_method_that_publishes_the_next_count() {
        let mut ctx = Ctx::detached();
        let Ok(mut counter) = Counter::start(&(), &mut ctx).await;
        counter.bump(Bump, &mut ctx);
        counter.bump(Bump, &mut ctx);
        assert_eq!(ctx.published(), &CounterState { count: 2 });
    }

    #[test]
    fn the_counter_has_no_work() {
        let work = Counter { count: 0 }.work(&Needs::default());
        assert_eq!(work.described(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_bump_through_the_mailbox_reaches_the_view() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Counter>::start(());
                running.until_available().await;
                running.mailbox.act(Bump);
                let state = until(&mut running.snapshot, |state| state.count == 1).await;
                assert_eq!(CounterView::project(&state, &()).count, 1);
                running.shutdown().await;
            })
            .await;
    }
}
