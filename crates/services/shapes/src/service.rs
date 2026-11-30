//! The shapes service: it publishes nothing and works for nothing.

use std::convert::Infallible;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;

use crate::view::{Arc, ShapesState, ShapesView, Sparkline, SparklineArea};

/// The shapes service. It has no backend, so it never fails.
#[derive(Debug)]
pub struct Shapes;

#[service(
    state = ShapesState,
    view = ShapesView,
    functions(Arc, Sparkline, SparklineArea)
)]
impl Shapes {
    fn start((): &(), ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        ctx.publish(ShapesState);
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::{Callable, Service as _, Value, check_generated};
    use atria_test_support::Running;
    use tokio::task::LocalSet;

    use super::*;

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Shapes::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn nothing_is_ever_worked_for() {
        assert_eq!(
            Shapes.work_for(&Demand::default()).described(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn the_functions_answer_through_the_definition() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Shapes>::start(());
                running.until_available().await;
                let definition = Shapes::definition();
                let global = &definition.globals[0];
                let contexts = global.contexts();
                let Some(Callable::Function(arc)) = global.callable("arc") else {
                    panic!("arc is a function");
                };
                let numbers = |numbers: [f64; 5]| numbers.map(Value::Number);
                assert_eq!(
                    arc.call(&contexts, &numbers([10.0, 10.0, 5.0, 0.0, 90.0]), 1.0),
                    Ok(Value::from("M 15 10 A 5 5 0 0 1 10 15"))
                );
                running.shutdown().await;
            })
            .await;
    }
}
