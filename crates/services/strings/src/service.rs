//! The strings service: it publishes nothing and works for nothing.

use std::convert::Infallible;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;

use crate::view::{
    Bytes, Capture, Duration, Filter, FirstMatch, Join, Lower, Matches, Number, Replace, Split,
    StringsState, StringsView, Trim, Upper,
};

/// The strings service. It has no backend, so it never fails, and the functions need no state.
#[derive(Debug)]
pub struct Strings;

#[service(
    state = StringsState,
    view = StringsView,
    functions(Matches, Replace, Capture, Split, FirstMatch, Join, Trim, Lower, Upper, Number,
              Bytes, Duration, Filter)
)]
impl Strings {
    fn start((): &(), ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        ctx.publish(StringsState);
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
        check_generated(&Strings::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn nothing_is_ever_worked_for() {
        assert_eq!(
            Strings.work_for(&Demand::default()).described(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn the_service_is_available_and_the_functions_answer_through_the_definition() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Strings>::start(());
                running.until_available().await;
                let definition = Strings::definition();
                let global = &definition.globals[0];
                assert!(global.queries.is_empty(), "nothing waits for the service");
                let contexts = global.contexts();
                let Some(Callable::Function(trim)) = global.callable("trim") else {
                    panic!("trim is a function");
                };
                assert_eq!(
                    trim.call(&contexts, &[Value::from("  x ")], 1.0),
                    Ok(Value::from("x"))
                );
                running.shutdown().await;
            })
            .await;
    }
}
