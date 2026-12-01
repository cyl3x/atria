//! What a handler reports of its action's attempt: [`Done`] for a call that ends at once or
//! refuses, [`Attempt`] for one that ends later, and what `?` makes of an error on the way.

use std::error::Error as StdError;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, PoisonError};

use super::handlers::Outcome;
use super::{Actor, Ctx};
use crate::definition::{Attempts, Call, Ended, Failed, Failure, FailureReason, Shared, Value};

/// Nothing: the error of a [`Done`] that only refuses.
#[derive(Debug, Clone, Copy)]
pub enum Never {}

/// How a handler of an action with an attempt fails.
#[derive(Debug)]
pub enum Fail<R, E = Never> {
    /// The call is refused: its attempt fails with the failure and the run goes on.
    Refused(Failure<R>),
    /// The service's own error: the run ends and starts again, and the attempt fails
    /// `unavailable`.
    Run(E),
}

/// What a handler of an action with an attempt returns: `Ok(())` when it worked or ends later
/// ([`Ctx::attempt`]), `Err(failure)` to fail the attempt and go on.
///
/// `Done<R, Error>`, for a handler that also uses `?` on the service's own `Error`, returns
/// `Result<(), Fail<R, Error>>`: that error ends the run, and a failure converts with `.into()`.
pub type Done<R, E = Never> = <E as DoneOf<R>>::Result;

/// The `Result` a [`Done`] stands for: a plain `Result<(), Failure<R>>` for a handler with no
/// error of its own ([`Never`]), and one that carries the service's error otherwise.
pub trait DoneOf<R> {
    /// The handler's return type.
    type Result;
}

impl<R> DoneOf<R> for Never {
    type Result = Result<(), Failure<R>>;
}

impl<R, E: StdError + 'static> DoneOf<R> for E {
    type Result = Result<(), Fail<R, E>>;
}

impl<R, E> From<Failure<R>> for Fail<R, E> {
    fn from(failure: Failure<R>) -> Self {
        Self::Refused(failure)
    }
}

impl<R, E: StdError + 'static> From<E> for Fail<R, E> {
    fn from(error: E) -> Self {
        Self::Run(error)
    }
}

/// The reason of a handler that reports no attempt: it returns nothing or a plain `Result`.
#[derive(Debug, Clone, Copy)]
pub enum Unreported {}

/// What a handler's reason type has to be for the global whose attempts it reports: that
/// global's `failure`, or none because the handler reports no attempt.
#[diagnostic::on_unimplemented(
    message = "this handler fails with `{Self}`, which isn't the global's failure `{F}`",
    label = "`Done<{F}>` is what a handler of this global returns",
    note = "a global's attempts fail with the one reason it names (`.failure::<…>()`); `Unreported` \
            is none"
)]
pub trait Reports<F> {}

impl<F: FailureReason> Reports<F> for F {}

impl<F> Reports<F> for Unreported {}

/// The attempt of an action or a query that has none: the `Attempt` of a derive without
/// `attempt` or `reports`.
#[derive(Debug, Clone, Copy)]
pub enum NoAttempt {}

/// The attempt of an action or a query that has one (`#[action(attempt)]`, `reports = …`,
/// `#[query(attempt)]`).
#[derive(Debug, Clone, Copy)]
pub enum HasAttempt {}

/// What a handler that reports its attempt returns: a reason derived with `FailureReason`.
/// [`Unreported`], what any other handler returns, isn't one.
#[diagnostic::on_unimplemented(
    message = "the handler of an action with an attempt has to report it",
    label = "this handler reports no attempt",
    note = "an attempt ends with its handler's `Done<…>`, with the global's `.failure::<…>()` \
            reason, or later through `ctx.attempt()` or a task that returns `Done<…>`"
)]
pub trait Reporting {}

/// What a global's failure is: a reason derived with `FailureReason`. [`Unreported`], the reason
/// of a global that names none, isn't one.
#[diagnostic::on_unimplemented(
    message = "an action or a query with an attempt needs its global to name a failure",
    label = "this global has no failure",
    note = "name the reason of the global's attempts with `.failure::<…>()`; an internal action \
            has no callback, so no attempt"
)]
pub trait Failing {}

/// What an action's handler may return, by its action's attempt: an action with one reports it
/// (`Done<…>`), one without may or may not.
pub trait Reported<Reason> {}

impl<Reason> Reported<Reason> for NoAttempt {}

impl<Reason: Reporting> Reported<Reason> for HasAttempt {}

/// Where an action or a query may stand, by its attempt: one with an attempt only on a global that
/// has a `failure`.
pub trait Allowed<R> {}

impl<R> Allowed<R> for NoAttempt {}

impl<R: Failing> Allowed<R> for HasAttempt {}

impl<R: FailureReason, X: StdError + 'static> Outcome<X> for Result<(), Failure<R>> {
    const REPORTS: bool = true;
    type Reason = R;

    fn finish<S: Actor<Error = X>>(self, ctx: &mut Ctx<S>) -> Result<(), X> {
        if let Err(failure) = self {
            ctx.fail_current(failure);
        }
        Ok(())
    }
}

impl<R: FailureReason, E: StdError + 'static> Outcome<E> for Result<(), Fail<R, E>> {
    const REPORTS: bool = true;
    type Reason = R;

    fn finish<S: Actor<Error = E>>(self, ctx: &mut Ctx<S>) -> Result<(), E> {
        match self {
            Ok(()) => Ok(()),
            Err(Fail::Refused(failure)) => {
                ctx.fail_current(failure);
                Ok(())
            }
            Err(Fail::Run(error)) => Err(error),
        }
    }
}

/// What a call's end is held in until the handler that made it has published its state.
pub(super) type Outbox = Arc<Mutex<Vec<(Call, Ended)>>>;

/// An attempt that ends later than its handler: kept in the actor's state or moved into a call's
/// closure, and resolved with [`done`](Self::done), [`fail`](Self::fail) or [`end`](Self::end).
///
/// One dropped unresolved fails, so a forgotten one shows, after the state of the turn it was
/// dropped in. It is inert for an action without an attempt. `R` is the reason it fails with: a
/// field or a call's output that keeps one names it, and a reason of another enum is refused.
pub struct Attempt<R> {
    call: Option<Call>,
    attempts: Arc<Attempts>,
    outbox: Outbox,
    reason: PhantomData<fn(R)>,
}

impl<R> fmt::Debug for Attempt<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attempt")
            .field("call", &self.call)
            .finish_non_exhaustive()
    }
}

impl<R> Attempt<R> {
    pub(super) fn new(call: Option<Call>, attempts: Arc<Attempts>, outbox: Outbox) -> Self {
        Self {
            call,
            attempts,
            outbox,
            reason: PhantomData,
        }
    }

    /// The call of the attempt, which a task or a call's result then ends; `None` when it is inert.
    pub(super) fn into_call(mut self) -> Option<Call> {
        self.call.take()
    }

    /// The attempt worked. Shown once the state that caused it is published.
    pub fn done(mut self) {
        self.finish(Ended::Done);
    }

    /// The attempt failed with `failure`. Shown once the state that caused it is published.
    pub fn fail(mut self, failure: Failure<R>)
    where
        R: FailureReason,
    {
        self.finish(Ended::Failed(failed_of(failure)));
    }

    /// The attempt ended as `result` says: `Ok` is [`done`](Self::done), an `Err` is
    /// [`fail`](Self::fail).
    pub fn end(self, result: Result<(), Failure<R>>)
    where
        R: FailureReason,
    {
        match result {
            Ok(()) => self.done(),
            Err(failure) => self.fail(failure),
        }
    }

    /// Whether this call is still its attempt's latest and open: false once a newer call
    /// replaced it or it ended, so a service can stop following it.
    pub fn is_current(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| self.attempts.is_current(call))
    }

    fn finish(&mut self, ended: Ended) {
        if let Some(call) = self.call.take() {
            self.outbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((call, ended));
        }
    }
}

impl<R> Drop for Attempt<R> {
    fn drop(&mut self) {
        if self.call.is_some() {
            // through the outbox, as an end is: the state that made the actor drop it shows first
            let failed = Failed::shared(Shared::Failed, "the service stopped following it");
            self.finish(Ended::Failed(failed));
        }
    }
}

/// The failure as the table holds it: the reason's variant name and the detail.
pub(crate) fn failed_of<R: FailureReason>(failure: Failure<R>) -> Failed {
    let reason = match failure.reason.to_value() {
        Value::Enum { variant, .. } => variant,
        _ => "failed".into(),
    };
    Failed {
        reason,
        detail: failure.detail,
    }
}
