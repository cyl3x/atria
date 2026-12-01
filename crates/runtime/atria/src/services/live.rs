//! A started service as the UI thread holds it, whatever its type: [`Live`] over the ends
//! [`Services::spawn`](atria_core::runtime::Services::spawn) returns, and the task on the services
//! thread that tells the UI thread what changed.

use std::any::Any;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use atria_core::Availability;
use atria_core::actor::{Demand, SnapshotOf};
use atria_core::definition::{Answer, AnyQuery, Failed, Service, Wants};
use atria_core::runtime::{
    Attempts, BoxedAction, BoxedEvent, Events, Mailbox, ServiceHandle, Services,
};
use tokio::sync::watch;

/// What the services thread tells the UI thread about one run of a service.
pub(crate) enum Update {
    /// Its state or its availability changed: the UI thread reads the latest of both, so a
    /// change of one never hides a change of the other.
    Changed,
    /// It emitted an event, which follows the state that caused it.
    Event(BoxedEvent),
    /// Its stop has ended.
    Stopped,
}

impl std::fmt::Debug for Update {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Changed => "Changed",
            Self::Event(_) => "Event",
            Self::Stopped => "Stopped",
        })
    }
}

/// Where a run's [`Update`]s go.
pub(crate) type Tell = Arc<dyn Fn(Update) + Send + Sync>;

/// A service's latest snapshot, its state erased.
#[derive(Clone)]
pub(crate) struct Latest {
    /// The state: the service's `State`.
    pub(crate) state: Arc<dyn Any + Send + Sync>,
    /// The answers to the queries asked.
    pub(crate) answers: Arc<HashMap<AnyQuery, Answer>>,
    /// Why the queries that failed have.
    pub(crate) failures: Arc<HashMap<AnyQuery, Failed>>,
}

/// A wait for a service, which ends when it has done what was asked.
pub(crate) type Wait = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A started service. UI thread.
pub(crate) trait Live {
    /// What it published last.
    fn latest(&self) -> Latest;
    /// What it published last of whether it reaches its backend.
    fn availability(&self) -> Availability;
    /// Sends an action.
    fn send(&self, action: BoxedAction);
    /// Sets what the windows want of it.
    fn demand(&self, demand: Demand<Wants, AnyQuery>);
    /// Resolves once it has handled the demand and the actions sent before the call and what else
    /// was ready, so its snapshot holds what that demand starts.
    fn settled(&self) -> Wait;
    /// Resolves once it has handled what was sent before the call, and the calls, blocking jobs
    /// and tasks it started after the latest action have ended: an action it started is done.
    /// What it started earlier isn't waited for ([`Mailbox::quiet`]).
    fn quiet(&self) -> Wait;
    /// Tells it to stop; [`Update::Stopped`] follows once it has.
    fn stop(&self);
}

struct Started<S: Service> {
    mailbox: Mailbox<S>,
    snapshot: watch::Receiver<SnapshotOf<S>>,
    availability: watch::Receiver<Availability>,
    handle: ServiceHandle,
}

impl<S: Service> Live for Started<S> {
    fn latest(&self) -> Latest {
        // cloned out at once: the actor's next publish waits for the borrow
        let snapshot = self.snapshot.borrow().clone();
        Latest {
            state: snapshot.value,
            answers: snapshot.answers,
            failures: snapshot.query_failures,
        }
    }

    fn availability(&self) -> Availability {
        self.availability.borrow().clone()
    }

    fn send(&self, action: BoxedAction) {
        self.mailbox.send(action);
    }

    fn demand(&self, demand: Demand<Wants, AnyQuery>) {
        self.mailbox.demand(demand);
    }

    fn settled(&self) -> Wait {
        Box::pin(self.mailbox.settled())
    }

    fn quiet(&self) -> Wait {
        Box::pin(self.mailbox.quiet())
    }

    fn stop(&self) {
        self.handle.stop();
    }
}

/// Starts `S` for `config` on `services`, and a task beside it that tells `tell` what changed.
///
/// # Errors
///
/// When the services thread has ended.
pub(crate) fn start<S: Service>(
    services: &Services,
    config: S::Config,
    tell: Tell,
    attempts: Arc<Attempts>,
) -> Result<Box<dyn Live>, atria_core::Error> {
    let spawned = services.spawn_with::<S>(config, attempts)?;
    services.runtime().spawn(forward(
        spawned.snapshot.clone(),
        spawned.availability.clone(),
        spawned.events,
        spawned.handle.clone(),
        tell,
    ));
    Ok(Box::new(Started {
        mailbox: spawned.mailbox,
        snapshot: spawned.snapshot,
        availability: spawned.availability,
        handle: spawned.handle,
    }))
}

/// Tells `tell` of every change and event of one run, until the run has ended.
pub(crate) async fn forward<T: Send + Sync, A: Send + Sync>(
    mut snapshot: watch::Receiver<T>,
    mut availability: watch::Receiver<A>,
    mut events: Events,
    handle: ServiceHandle,
    tell: Tell,
) {
    // each branch is cancel-safe: a change is marked seen, and an event taken, only when ready
    loop {
        tokio::select! {
            changed = snapshot.changed() => match changed {
                Ok(()) => tell(Update::Changed),
                Err(_) => break,
            },
            changed = availability.changed() => match changed {
                Ok(()) => tell(Update::Changed),
                Err(_) => break,
            },
            event = events.next() => match event {
                Some(event) => tell(Update::Event(event)),
                None => break,
            },
        }
    }
    // the events emitted before the end still reach the windows
    while let Some(event) = events.next().await {
        tell(Update::Event(event));
    }
    handle.stopped().await;
    tell(Update::Stopped);
}
