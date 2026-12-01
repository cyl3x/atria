//! The strings service: the text functions of `Strings`.

use std::convert::Infallible;
use std::future::{Future, ready};

use atria_core::actor::{Ctx, Service, Surface};

use crate::view::{
    Bytes, Capture, Duration, Filter, FirstMatch, Join, Lower, Matches, Number, Replace, Split,
    StringsState, StringsView, Trim, Upper,
};

/// The strings service. It has no backend and runs nothing; its functions answer on the UI thread.
#[derive(Debug)]
pub struct Strings;

impl Service for Strings {
    const NAME: &'static str = "strings";
    type Config = ();
    type State = StringsState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<StringsView>()
            .function::<Matches, _>()
            .function::<Replace, _>()
            .function::<Capture, _>()
            .function::<Split, _>()
            .function::<FirstMatch, _>()
            .function::<Join, _>()
            .function::<Trim, _>()
            .function::<Lower, _>()
            .function::<Upper, _>()
            .function::<Number, _>()
            .function::<Bytes, _>()
            .function::<Duration, _>()
            .function::<Filter, _>();
    }

    fn start((): &(), ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(StringsState);
        ready(Ok(Self))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::Needs;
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
            Strings.work(&Needs::default()).described(),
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
