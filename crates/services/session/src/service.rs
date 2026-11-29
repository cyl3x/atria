//! The [`Session`] service: logind's answers about each action, and the actions it takes.

use std::task::{Context, Poll};

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;
use atria_core::error_chain;
use atria_dbus::{Name, wait_any};
use futures_util::future::{try_join, try_join_all};
use tracing::warn;

use crate::Error;
use crate::logind::{Events, Logind, MANAGER_NAME, Source};
use crate::state::{Action, Perform, SessionAction, SessionActionKind, SessionState};

/// Where the service finds its backend. Explicit, so that a test can't reach the real one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the bus logind is on, the system bus.
    pub system_bus: String,
}

impl Backends {
    /// The machine's own: the system bus at `$DBUS_SYSTEM_BUS_ADDRESS` or, where that's unset, the
    /// standard address.
    #[must_use]
    pub fn system() -> Self {
        Self {
            system_bus: atria_dbus::system_bus_address(),
        }
    }
}

/// The session service. A run asks logind about every action and publishes the answers, then
/// takes the actions it's told to. While a counting window reads `actions` the answers are read
/// again whenever a session comes or goes, a shutdown starts, or logind's `BlockInhibited`
/// changes (and with them who blocks each action) (a closing session makes logind answer `challenge`, and nothing signals the end of
/// that); logind sends no signal when polkit's rules change. Fails with:
///
/// - [`Error::Logind`], when the bus or logind can't be asked: [`Recovery::Unavailable`] where
///   logind isn't there, [`Recovery::Retry`] otherwise;
/// - [`Error::Watch`], when following logind fails: [`Recovery::Retry`].
///
/// An action logind refuses is logged; it doesn't end the run.
///
/// [`Recovery::Unavailable`]: atria_core::Recovery::Unavailable
/// [`Recovery::Retry`]: atria_core::Recovery::Retry
#[derive(Debug)]
pub struct Session {
    logind: Logind,
    /// The subscriptions, while a window reads the actions.
    events: Option<Events>,
}

async fn read(logind: &Logind) -> Result<SessionState, Error> {
    // at once: logind with polkit takes 5 to 9 ms per answer
    let (permissions, inhibitors) = try_join(
        try_join_all(SessionActionKind::ALL.map(|id| async move {
            logind.can(id).await.map_err(|source| Error::Logind {
                method: id.can_method(),
                source: source.into(),
            })
        })),
        async {
            logind
                .inhibitors(&SessionActionKind::ALL)
                .await
                .map_err(|source| Error::Logind {
                    method: "ListInhibitors",
                    source: source.into(),
                })
        },
    )
    .await?;
    let actions = SessionActionKind::ALL
        .into_iter()
        .zip(permissions)
        .zip(inhibitors)
        .map(|((id, permission), inhibitors)| SessionAction {
            id,
            permission,
            inhibitors,
        })
        .collect();
    Ok(SessionState { actions })
}

#[service(
    state = SessionState,
    view = SessionState,
    name = "session",
    functions(Action),
    lane = SessionActionKind
)]
impl Session {
    async fn start(backends: &Backends, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let logind = Logind::connect(&backends.system_bus)
            .await
            .map_err(Error::Watch)?;
        ctx.publish(read(&logind).await?);
        Ok(Self {
            logind,
            events: None,
        })
    }

    /// The signals that can change an answer, while a window reads the answers.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if demand.reads(SessionState::ACTIONS) {
            work.held("logind", Self::follow, Self::unfollow);
        }
        if self.events.is_some() {
            work.source(
                "changes",
                |session: &mut Self, cx: &mut Context<'_>| {
                    session
                        .events
                        .as_mut()
                        .map_or(Poll::Pending, |events| events.poll_changed(cx))
                },
                Self::changed,
            );
        }
        work
    }

    async fn wait_for_backend(backends: &Backends, _cause: &Error) -> Result<(), Error> {
        wait_any(&backends.system_bus, &[Name::Exact(MANAGER_NAME)])
            .await
            .map_err(|source| Error::Watch(source.into()))
    }

    #[action]
    fn perform(&mut self, Perform { action_id }: Perform, ctx: &mut Ctx<Self>) {
        let logind = self.logind.clone();
        // a call logind hasn't answered (5 s at most) holds up only a later one for the same action
        ctx.detach_in(action_id, async move {
            if let Err(error) = logind.act(action_id).await {
                warn!(
                    method = action_id.method(),
                    error = error_chain(&error),
                    "logind refused an action"
                );
            }
        });
    }
}

impl Session {
    /// Subscribes before reading, so a change between the two is heard, and reads again: the
    /// answers published may be older than the windows' interest.
    async fn follow(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.events = Some(self.logind.watch().await.map_err(Error::Watch)?);
        ctx.publish(read(&self.logind).await?);
        Ok(())
    }

    fn unfollow(&mut self, _ctx: &mut Ctx<Self>) {
        self.events = None;
    }

    async fn changed(
        &mut self,
        changed: Result<(), Source>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        changed.map_err(Error::Watch)?;
        ctx.publish(read(&self.logind).await?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::{Service as _, check_generated};
    use atria_headless_fakes::logind::Logind as FakeLogind;
    use atria_test_support::PrivateBus;

    use super::*;
    use crate::state::SessionPermission;

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Session::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    async fn started(bus: &PrivateBus) -> (Session, Ctx<Session>) {
        let backends = Backends {
            system_bus: bus.address.clone(),
        };
        let mut ctx = Ctx::detached();
        let session = Session::start(&backends, &mut ctx).await.unwrap();
        (session, ctx)
    }

    #[tokio::test]
    async fn work_for_is_a_table_of_demand_and_state() {
        {
            let bus = PrivateBus::start();
            let (_logind, _actions) = FakeLogind::start(&bus.address, FakeLogind::permissive())
                .await
                .unwrap();
            let (mut session, mut ctx) = started(&bus).await;
            let reading: DemandOf<Session> = Demand::default().read(SessionState::ACTIONS);
            assert_eq!(
                session.work_for(&Demand::default()).described(),
                Vec::<String>::new()
            );
            assert_eq!(
                session.work_for(&reading).described(),
                ["logind[()](held, ())"]
            );

            session.follow(&mut ctx).await.unwrap();
            assert_eq!(
                session.work_for(&reading).described(),
                ["logind[()](held, ())", "changes"]
            );
            session.unfollow(&mut ctx);
            assert_eq!(
                session.work_for(&reading).described(),
                ["logind[()](held, ())"]
            );
        }
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_call_settles_into_the_ctx() {
        {
            let bus = PrivateBus::start();
            let (_logind, mut actions) = FakeLogind::start(&bus.address, FakeLogind::permissive())
                .await
                .unwrap();
            let (mut session, mut ctx) = started(&bus).await;
            assert!(
                ctx.published()
                    .actions
                    .iter()
                    .any(|action| action.id == SessionActionKind::Reboot)
            );
            assert!(
                ctx.published()
                    .actions
                    .iter()
                    .all(|action| action.permission == SessionPermission::Yes)
            );

            session.perform(
                Perform {
                    action_id: SessionActionKind::Reboot,
                },
                &mut ctx,
            );
            Ctx::settle(&mut session, &mut ctx).await.unwrap();
            assert_eq!(
                actions.recv().await.as_deref(),
                Some("Reboot interactive=true")
            );
        }
    }
}
