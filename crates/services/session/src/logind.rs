//! logind's manager on the system bus: which actions it allows the session, and taking them.

use std::pin::Pin;
use std::task::{Context, Poll};

use atria_core::actor::PollNext;
use atria_core::bounded_line;
use atria_dbus::{Bus, own_session};
use futures_core::Stream;
use tracing::debug;
use zbus::fdo::{PropertiesChangedStream, PropertiesProxy};
use zbus::proxy::CacheProperties;
use zbus_systemd::login1::{
    ManagerProxy, PrepareForShutdownStream, SessionNewStream, SessionProxy, SessionRemovedStream,
};

use crate::state::{
    MAX_INHIBITORS, MAX_TEXT, SessionActionKind, SessionInhibitor, SessionPermission,
};

/// logind's bus name and the manager's object path.
pub(crate) const MANAGER_NAME: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";

/// A boxed error, which keeps zbus's and atria-dbus's types out of the public interface.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync>;

/// logind's manager, and the bus it's on for the shell's own session. Cheap to clone: the
/// handles share one connection.
#[derive(Debug, Clone)]
pub(crate) struct Logind {
    manager: ManagerProxy<'static>,
    bus: Bus,
}

/// What can change an answer: sessions that come and go (a closing one makes logind answer
/// `challenge`), a shutdown that starts, and the manager's `BlockInhibited`.
#[derive(Debug)]
pub(crate) struct Events {
    session_new: SessionNewStream,
    session_removed: SessionRemovedStream,
    prepare_for_shutdown: PrepareForShutdownStream,
    /// The manager's `PropertiesChanged`, of which only `BlockInhibited` counts: a property
    /// stream of a proxy without a cache ends at once (zbus), and a cache would fetch every
    /// property of the manager for one.
    properties: PropertiesChangedStream,
}

impl Events {
    /// The next thing that can change an answer, with its waker kept in the streams. `Err` names
    /// the stream that ended: only a closed connection ends one.
    pub(crate) fn poll_changed(&mut self, context: &mut Context<'_>) -> Poll<Result<(), Source>> {
        let ended = |name: &str| Source::from(format!("logind's {name} stream ended"));
        for (name, poll) in [
            (
                "SessionNew",
                Pin::new(&mut self.session_new)
                    .poll_next(context)
                    .map(|item| item.is_some()),
            ),
            (
                "SessionRemoved",
                Pin::new(&mut self.session_removed)
                    .poll_next(context)
                    .map(|item| item.is_some()),
            ),
            (
                "PrepareForShutdown",
                Pin::new(&mut self.prepare_for_shutdown)
                    .poll_next(context)
                    .map(|item| item.is_some()),
            ),
        ] {
            if let Poll::Ready(alive) = poll {
                return Poll::Ready(if alive { Ok(()) } else { Err(ended(name)) });
            }
        }
        // other properties of the manager change too; only BlockInhibited is news here
        loop {
            match Pin::new(&mut self.properties).poll_next(context) {
                Poll::Ready(Some(signal)) if names_block_inhibited(&signal) => {
                    return Poll::Ready(Ok(()));
                }
                Poll::Ready(Some(_other)) => {}
                Poll::Ready(None) => return Poll::Ready(Err(ended("PropertiesChanged"))),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl PollNext for Events {
    type Item = Result<(), Source>;

    fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_changed(context).map(Some)
    }
}

impl Logind {
    /// Connects to the bus at `address`; logind itself is first asked by the first call.
    pub(crate) async fn connect(address: &str) -> Result<Self, Source> {
        let bus = Bus::connect(address).await?;
        let manager = ManagerProxy::builder(bus.connection())
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        Ok(Self { manager, bus })
    }

    /// Subscribes to what can change an answer. Call it before reading the answers, so a change
    /// between the read and the first wait is not lost.
    pub(crate) async fn watch(&self) -> Result<Events, Source> {
        Ok(Events {
            session_new: self.manager.receive_session_new().await?,
            session_removed: self.manager.receive_session_removed().await?,
            prepare_for_shutdown: self.manager.receive_prepare_for_shutdown().await?,
            properties: PropertiesProxy::builder(self.manager.inner().connection())
                .destination(MANAGER_NAME)
                .path(MANAGER_PATH)
                .cache_properties(CacheProperties::No)
                .build()
                .await?
                .receive_properties_changed()
                .await?,
        })
    }

    /// What logind lets the user do with `action`: its `yes`, or what a `challenge` or a block
    /// asks of them, or `no`. Log out has no `Can…` call and is permitted when the shell has a
    /// session to end.
    pub(crate) async fn can(
        &self,
        action: SessionActionKind,
    ) -> Result<SessionPermission, zbus::Error> {
        let answer = match action {
            SessionActionKind::PowerOff => self.manager.can_power_off().await?,
            SessionActionKind::Reboot => self.manager.can_reboot().await?,
            SessionActionKind::Suspend => self.manager.can_suspend().await?,
            SessionActionKind::Hibernate => self.manager.can_hibernate().await?,
            // a shell outside any session has none to end: that is not logind failing
            SessionActionKind::LogOut => {
                return Ok(if own_session(&self.bus).await.is_ok() {
                    SessionPermission::Yes
                } else {
                    SessionPermission::No
                });
            }
        };
        debug!(method = action.can_method(), answer, "logind answered");
        Ok(SessionPermission::of_answer(&answer))
    }

    /// The `block` locks logind lists whose `what` covers each of `actions`, in logind's order.
    /// Only `BlockInhibited` is read when it names neither `shutdown` nor `sleep`: then nothing
    /// is listed, and the empty lists cost one call.
    pub(crate) async fn inhibitors(
        &self,
        actions: &[SessionActionKind],
    ) -> Result<Vec<Vec<SessionInhibitor>>, zbus::Error> {
        let blocked = self.manager.block_inhibited().await?;
        if !names_any(&blocked, &["shutdown", "sleep"]) {
            return Ok(actions.iter().map(|_| Vec::new()).collect());
        }
        let listed = self.manager.list_inhibitors().await?;
        Ok(actions
            .iter()
            .map(|action| {
                let Some(word) = action.covered_by() else {
                    return Vec::new();
                };
                listed
                    .iter()
                    .filter(|(what, _who, _why, mode, ..)| {
                        mode == "block" && names_any(what, &[word])
                    })
                    .take(MAX_INHIBITORS)
                    .map(|(_what, who, why, ..)| SessionInhibitor {
                        application: bounded_line(who.as_str(), MAX_TEXT),
                        reason: bounded_line(why.as_str(), MAX_TEXT),
                    })
                    .collect()
            })
            .collect())
    }

    /// Takes `action`, interactive: a blocked or `challenge` one asks polkit, which prompts through the
    /// session's agent, or refuses at once when none is registered.
    pub(crate) async fn act(&self, action: SessionActionKind) -> zbus::Result<()> {
        match action {
            SessionActionKind::PowerOff => self.manager.power_off(true).await,
            SessionActionKind::Reboot => self.manager.reboot(true).await,
            SessionActionKind::Suspend => self.manager.suspend(true).await,
            SessionActionKind::Hibernate => self.manager.hibernate(true).await,
            SessionActionKind::LogOut => self.terminate_own_session().await,
        }
    }

    /// Asks logind to end the session this process belongs to (the one `own_session` finds).
    async fn terminate_own_session(&self) -> zbus::Result<()> {
        let session = SessionProxy::builder(self.bus.connection())
            .path(own_session(&self.bus).await?)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        session.terminate().await
    }
}

/// Whether `signal` changed or invalidated the manager's `BlockInhibited`.
fn names_block_inhibited(signal: &zbus::fdo::PropertiesChanged) -> bool {
    signal.args().is_ok_and(|args| {
        args.interface_name() == "org.freedesktop.login1.Manager"
            && (args.changed_properties().contains_key("BlockInhibited")
                || args.invalidated_properties().contains(&"BlockInhibited"))
    })
}

/// Whether a colon-separated `what` (`sleep:idle`) has one of `words`.
fn names_any(what: &str, words: &[&str]) -> bool {
    what.split(':').any(|word| words.contains(&word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_found_among_the_colon_separated_ones() {
        assert!(names_any("sleep:idle", &["shutdown", "sleep"]));
        assert!(names_any("shutdown", &["shutdown"]));
        assert!(!names_any("", &["shutdown", "sleep"]));
        assert!(!names_any("idle:handle-power-key", &["shutdown", "sleep"]));
        assert!(!names_any("shutdowns", &["shutdown"]));
    }
}
