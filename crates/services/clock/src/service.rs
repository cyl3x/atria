//! The clock service: the time, published at every tick of `now`'s rate while a window reads it.

use std::convert::Infallible;
use std::future::{Future, ready};

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};

use crate::view::{ClockState, ClockView, Date, DaysInMonth, Format, FormatIn, Parts};

/// The clock service. It has no backend that can be missing, so it never fails, and keeps
/// nothing: every tick publishes the wall clock's second, and an equal second wakes nobody.
#[derive(Debug)]
pub struct Clock;

impl Service for Clock {
    const NAME: &'static str = "clock";
    type Config = ();
    type State = ClockState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<ClockView>()
            .function::<Format, _>()
            .function::<Parts, _>()
            .function::<FormatIn, _>()
            .function::<Date, _>()
            .function::<DaysInMonth, _>();
    }

    fn start((): &(), ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(ClockState::current());
        ready(Ok(Self))
    }

    /// A timer at the rate the windows read `now` at, on the wall clock's multiples of it; none
    /// while nothing reads it.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        if let Some(rate) = needs.rate(ClockView::NOW) {
            work.every("tick", rate, Self::tick);
        }
        work
    }
}

impl Clock {
    fn tick(&mut self, ctx: &mut Ctx<Self>) {
        ctx.publish(ClockState::current());
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use atria_core::actor::Demand;
    use atria_core::definition::{Callable, Demanded, Service as _, Value, check_generated};
    use atria_core::until_next;
    use atria_test_support::{Running, until};
    use tokio::task::LocalSet;
    use tokio::time::timeout;

    use super::*;

    fn reading(rate: Option<Duration>) -> Needs<Clock> {
        rate.map_or_else(Needs::default, |rate| {
            Needs::default().read_every(ClockView::NOW, rate)
        })
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Clock::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_read_ticks_on_the_minute_and_a_rate_ask_at_its_interval() {
        let definition = Clock::definition();
        let mut demanded = Demanded::default();
        demanded.read(ClockView::NOW);
        let plain = definition.demand(&demanded, &mut |_| {});
        assert_eq!(plain.rate(ClockView::NOW), Some(Duration::from_secs(60)));
        demanded.call("Clock", "now-every", vec![Value::Number(1000.0)], 1.0);
        let seconds = definition.demand(&demanded, &mut |_| {});
        assert_eq!(seconds.rate(ClockView::NOW), Some(Duration::from_secs(1)));
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default()
        );
    }

    #[test]
    fn work_is_a_table_of_needs() {
        for (rate, expected) in [
            (None, vec![]),
            (Some(Duration::from_secs(60)), vec!["tick[()](60s, ())"]),
            (Some(Duration::from_secs(1)), vec!["tick[()](1s, ())"]),
        ] {
            assert_eq!(Clock.work(&reading(rate)).described(), expected);
        }
    }

    #[test]
    fn a_tick_is_a_plain_method_that_publishes_the_time() {
        let mut ctx = Ctx::detached();
        Clock.tick(&mut ctx);
        assert!((ctx.published().now - ClockState::current().now).abs() <= 2);
    }

    #[test]
    fn the_functions_are_answered_through_the_definition() {
        let definition = Clock::definition();
        let global = &definition.globals[0];
        let names: Vec<&str> = global
            .functions
            .iter()
            .map(|function| function.name)
            .collect();
        assert_eq!(
            names,
            ["format", "parts", "format-in", "date", "days-in-month"]
        );
        let Some(Callable::Function(format_in)) = global.callable("format-in") else {
            panic!("format-in is a function");
        };
        let contexts = global.contexts();
        let arguments = [
            Value::Number(1_794_146_730.0),
            Value::from("UTC"),
            Value::from("%H:%M"),
        ];
        assert_eq!(
            format_in.call(&contexts, &arguments, 1.0),
            Ok(Value::from("14:05"))
        );
        let Some(Callable::Function(days)) = global.callable("days-in-month") else {
            panic!("days-in-month is a function");
        };
        assert_eq!(
            days.call(&contexts, &[Value::Number(2024.0), Value::Number(2.0)], 1.0),
            Ok(Value::Number(29.0))
        );
        assert!(global.queries.is_empty(), "nothing waits for the service");
    }

    #[tokio::test]
    async fn the_first_state_exists_before_the_service_runs() {
        LocalSet::new()
            .run_until(async {
                let running = Running::<Clock>::start(());
                let first = running.snapshot.borrow().now;
                assert!((first - ClockState::current().now).abs() <= 2);
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn seconds_tick_while_asked_and_the_minute_otherwise() {
        LocalSet::new()
            .run_until(async {
                // a minute boundary inside the test is a legitimate tick
                let to_minute = until_next(Duration::from_secs(60));
                if to_minute < Duration::from_secs(8) {
                    tokio::time::sleep(to_minute + Duration::from_millis(100)).await;
                }
                let mut running = Running::<Clock>::start(());
                running
                    .mailbox
                    .demand(reading(Some(Duration::from_secs(60))).raw().clone());
                running.until_available().await;
                let first = running.snapshot.borrow_and_update().now;
                assert!(
                    timeout(Duration::from_millis(1_500), running.snapshot.changed())
                        .await
                        .is_err(),
                    "nothing until the minute while the second isn't asked"
                );

                running
                    .mailbox
                    .demand(reading(Some(Duration::from_secs(1))).raw().clone());
                let second = until(&mut running.snapshot, |clock| clock.now > first).await;
                until(&mut running.snapshot, |clock| clock.now > second.now).await;

                running
                    .mailbox
                    .demand(reading(Some(Duration::from_secs(60))).raw().clone());
                tokio::time::sleep(Duration::from_millis(100)).await;
                running.snapshot.borrow_and_update();
                assert!(
                    timeout(Duration::from_millis(1_500), running.snapshot.changed())
                        .await
                        .is_err(),
                    "and nothing once it isn't"
                );
                running.shutdown().await;
            })
            .await;
    }
}
