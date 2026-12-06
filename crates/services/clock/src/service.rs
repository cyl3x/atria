//! The clock service: the time, published at every tick of `now`'s rate while a window reads it.

use std::convert::Infallible;
use std::future::{Future, ready};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};

use crate::view::{
    ClockState, ClockView, Date, DaysInMonth, Format, FormatIn, MonthGrid, Parts, Remaining,
};

/// How far past a second boundary the `remaining` timer fires, so a clock read then shows it.
const PAST: f64 = 0.005;

/// Ends further away than this (about 35,000 years) get no ticks: past it a float can't tell
/// the seconds apart.
const FAR: f64 = 1.0e12;

/// The ends the windows ask `remaining` of.
#[derive(Debug, PartialEq)]
struct Ends(Vec<f64>);

/// The clock service. It has no backend that can be missing, so it never fails: every tick
/// publishes the wall clock's second, and an equal second wakes nobody. It keeps the ends
/// `remaining` is asked about, and when the next of their seconds is due.
#[derive(Debug, Default)]
pub struct Clock {
    ends: Vec<f64>,
    due: Option<SystemTime>,
}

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
            .function::<DaysInMonth, _>()
            .function::<MonthGrid, _>()
            .query::<Remaining>();
    }

    fn start((): &(), ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(ClockState::current());
        ready(Ok(Self::default()))
    }

    /// A timer at the rate the windows read `now` at, on the wall clock's multiples of it; none
    /// while nothing reads it. While `remaining` is asked, one more timer at the next second of
    /// any of its ends.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        if let Some(rate) = needs.rate(ClockView::NOW) {
            work.every("tick", rate, Self::tick);
        }
        let mut ends: Vec<f64> = needs
            .queries::<Remaining>()
            .map(|asked| asked.end)
            .collect();
        if !ends.is_empty() {
            ends.sort_by(f64::total_cmp);
            work.hold_with("ends", Ends(ends), Self::asked, Self::forgotten)
                .at_wall("remaining", self.due, Self::second_passed);
        }
        work
    }
}

impl Clock {
    fn tick(&mut self, ctx: &mut Ctx<Self>) {
        ctx.publish(ClockState::current());
    }

    fn asked(&mut self, ends: &Ends, ctx: &mut Ctx<Self>) {
        self.ends.clone_from(&ends.0);
        self.answer_remaining(ctx);
    }

    fn forgotten(&mut self, _ctx: &mut Ctx<Self>) {
        self.ends.clear();
        self.due = None;
    }

    fn second_passed(&mut self, ctx: &mut Ctx<Self>) {
        self.answer_remaining(ctx);
    }

    /// Answers every end as of now and sets the timer to the next second of any end that has one.
    fn answer_remaining(&mut self, ctx: &mut Ctx<Self>) {
        let now = wall_seconds();
        for &end in &self.ends {
            ctx.answer(&Remaining { end }, remaining(end, now));
        }
        self.due = next_due(&self.ends, now)
            .and_then(|due| UNIX_EPOCH.checked_add(Duration::try_from_secs_f64(due).ok()?));
    }
}

fn wall_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64())
}

/// The seconds left until `end` at `now`, rounded up; zero at and after it.
fn remaining(end: f64, now: f64) -> Duration {
    let left = end - now;
    if left.is_nan() || left <= 0.0 {
        return Duration::ZERO;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "left is positive, and a float to int `as` saturates"
    )]
    Duration::from_secs(left.ceil() as u64)
}

/// The first moment after `now` that is a whole number of seconds before one of `ends`, a little
/// past it; `None` once every end has passed (or is too far away to tell its seconds apart).
fn next_due(ends: &[f64], now: f64) -> Option<f64> {
    ends.iter()
        .filter_map(|&end| {
            let left = end - now;
            if left.is_nan() || left + PAST / 2.0 <= 0.0 || left > FAR {
                return None;
            }
            // the last whole second before the end that is still ahead; half of `PAST` of slack
            // keeps a timer that fired at its moment from being set to it again
            let seconds = ((left + PAST / 2.0).ceil() - 1.0).max(0.0);
            Some(end - seconds + PAST)
        })
        .min_by(f64::total_cmp)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use atria_core::actor::Demand;
    use atria_core::definition::{
        AnyQuery, Callable, Demanded, Service as _, Value, Wants, check_generated,
    };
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

    fn demand(rate: Duration) -> Demand<Wants, AnyQuery> {
        Demand::default().read_every(ClockView::NOW, rate)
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
    fn a_call_of_remaining_is_a_query_once_per_end_and_nothing_else_reads() {
        let definition = Clock::definition();
        let mut demanded = Demanded::default();
        for end in [90.5, 90.5, 120.0] {
            demanded.call("Clock", "remaining", vec![Value::Number(end)], 1.0);
        }
        let demand = definition.demand(&demanded, &mut |_| {});
        let ends: Vec<f64> = demand.queries::<Remaining>().map(|ask| ask.end).collect();
        assert_eq!(ends, [90.5, 120.0]);
        assert_eq!(demand.rate(ClockView::NOW), None, "no tick of `now`");
    }

    #[test]
    fn work_is_a_table_of_needs() {
        for (rate, expected) in [
            (None, vec![]),
            (Some(Duration::from_secs(60)), vec!["tick[()](60s, ())"]),
            (Some(Duration::from_secs(1)), vec!["tick[()](1s, ())"]),
        ] {
            assert_eq!(Clock::default().work(&reading(rate)).described(), expected);
        }
    }

    #[test]
    fn a_tick_is_a_plain_method_that_publishes_the_time() {
        let mut ctx = Ctx::detached();
        Clock::default().tick(&mut ctx);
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
            [
                "format",
                "parts",
                "format-in",
                "date",
                "days-in-month",
                "month-grid"
            ]
        );
        assert_eq!(global.queries.len(), 1, "remaining waits for the service");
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
    }

    fn asking(ends: &[f64]) -> Needs<Clock> {
        ends.iter().fold(Needs::default(), |needs, &end| {
            needs.query(Remaining { end })
        })
    }

    fn secs(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    #[test]
    fn the_time_left_steps_in_whole_seconds_and_stops_at_zero() {
        assert_eq!(remaining(100.4, 95.5), secs(5));
        assert_eq!(remaining(100.4, 96.39), secs(5));
        assert_eq!(remaining(100.4, 96.405), secs(4));
        assert_eq!(remaining(100.4, 100.39), secs(1));
        for now in [100.4, 100.41, 5_000.0, f64::INFINITY] {
            assert_eq!(remaining(100.4, now), Duration::ZERO, "{now}");
        }
        for end in [f64::NAN, f64::NEG_INFINITY, -3.0] {
            assert_eq!(remaining(end, 100.0), Duration::ZERO, "{end}");
        }
        assert_eq!(
            remaining(f64::INFINITY, 100.0),
            Duration::from_secs(u64::MAX)
        );
    }

    #[test]
    fn the_next_second_is_relative_to_each_end_and_none_follows_the_last() {
        assert_eq!(next_due(&[], 1.0), None);
        let due = |ends: &[f64], now: f64| next_due(ends, now).map(|due| (due * 1000.0).round());
        assert_eq!(due(&[100.4], 95.5), Some(96_405.0));
        assert_eq!(due(&[100.4], 96.406), Some(97_405.0), "the second after");
        assert_eq!(
            due(&[100.4], 96.405),
            Some(97_405.0),
            "a timer that fired at its moment is not set to it again"
        );
        assert_eq!(due(&[100.4], 99.5), Some(100_405.0));
        assert_eq!(due(&[100.4], 100.41), None, "at the end it is done");
        assert_eq!(due(&[100.4], 200.0), None, "and after");
        assert_eq!(
            due(&[100.4, 99.7], 95.5),
            Some(95_705.0),
            "the earlier of two ends"
        );
        assert_eq!(
            due(&[100.4, 99.7], 99.8),
            Some(100_405.0),
            "an end past is left out"
        );
        for end in [f64::NAN, f64::INFINITY, 1.0e18] {
            assert_eq!(next_due(&[end], 100.0), None, "{end}");
        }
    }

    #[test]
    fn work_is_nothing_at_rest_and_one_timer_for_every_end_asked() {
        assert_eq!(
            Clock::default().work(&Needs::default()).described().len(),
            0,
            "nothing at rest"
        );
        assert_eq!(
            Clock::default().work(&reading(Some(secs(60)))).described(),
            ["tick[()](60s, ())"],
            "reading `now` doesn't start the second timer"
        );
        let mut clock = Clock::default();
        let three = asking(&[1.5, 2.5, 3.5]);
        let before = clock.work(&three).described();
        assert_eq!(
            before.len(),
            1,
            "the ends are held, and no second is due yet: {before:?}"
        );
        clock.due = Some(UNIX_EPOCH + secs(9));
        let described = clock.work(&three).described();
        assert_eq!(
            described.len(),
            2,
            "one timer, not one per end: {described:?}"
        );
        assert!(described.iter().any(|item| item == "remaining(at)"));
        clock.due = None;
        assert_eq!(clock.work(&Needs::default()).described().len(), 0);
    }

    #[test]
    fn asking_answers_at_once_and_the_last_second_ends_the_timer() {
        let mut ctx = Ctx::detached();
        let mut clock = Clock::default();
        let end = wall_seconds() + 2.5;
        let ask = Remaining { end };
        ctx.set_needs(&asking(&[end]));
        clock.asked(&Ends(vec![end]), &mut ctx);
        assert_eq!(ctx.answer_of(&ask), Some(&secs(3)));
        assert!(clock.due.is_some());

        clock.ends = vec![wall_seconds() - 1.0];
        clock.answer_remaining(&mut ctx);
        assert_eq!(clock.due, None, "an end that has passed asks for no timer");

        clock.due = Some(UNIX_EPOCH);
        clock.forgotten(&mut ctx);
        assert!(clock.ends.is_empty() && clock.due.is_none());
    }

    #[tokio::test]
    async fn a_countdown_steps_every_second_and_stops_at_its_end() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Clock>::start(());
                running.until_available().await;
                let end = wall_seconds() + 2.5;
                let ask = Remaining { end };
                running
                    .mailbox
                    .demand(Demand::default().query(Remaining { end }));
                let mut seen = Vec::new();
                timeout(Duration::from_secs(6), async {
                    loop {
                        let answer = running
                            .snapshot
                            .borrow_and_update()
                            .answer_of(&ask)
                            .copied();
                        if let Some(answer) = answer
                            && seen.last() != Some(&answer)
                        {
                            seen.push(answer);
                        }
                        if seen.last() == Some(&Duration::ZERO) {
                            return;
                        }
                        running.snapshot.changed().await.unwrap();
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("it never reached 0: {seen:?}"));
                assert_eq!(seen, [secs(3), secs(2), secs(1), Duration::ZERO]);
                running.snapshot.borrow_and_update();
                assert!(
                    timeout(Duration::from_millis(2_200), running.snapshot.changed())
                        .await
                        .is_err(),
                    "nothing follows the end"
                );
                running.shutdown().await;
            })
            .await;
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
                running.mailbox.demand(demand(Duration::from_secs(60)));
                running.until_available().await;
                let first = running.snapshot.borrow_and_update().now;
                assert!(
                    timeout(Duration::from_millis(1_500), running.snapshot.changed())
                        .await
                        .is_err(),
                    "nothing until the minute while the second isn't asked"
                );

                running.mailbox.demand(demand(Duration::from_secs(1)));
                let second = until(&mut running.snapshot, |clock| clock.now > first).await;
                until(&mut running.snapshot, |clock| clock.now > second.now).await;

                running.mailbox.demand(demand(Duration::from_secs(60)));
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
