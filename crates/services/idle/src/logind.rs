//! logind's idle blocks: `BlockInhibited` on the system bus's manager, and who holds them.

use std::pin::Pin;
use std::task::{Context, Poll};

use atria_core::actor::PollNext;
use atria_core::bounded_line;
use atria_dbus::{Bus, own_session};
use futures_core::Stream;
use zbus::proxy::PropertyStream;
use zbus_systemd::login1::{ManagerProxy, SessionProxy};

use crate::error::Source;
use crate::held::MAX_HELD;
use crate::state::{Inhibitor, InhibitorSource, MAX_TEXT};

/// The first user id of a login account: below it are root and the system's services, whose idle
/// locks (a backup, a media daemon) count like the user's own.
const FIRST_LOGIN_UID: u32 = 1000;

/// The manager of the system bus, and its `BlockInhibited` changes.
#[derive(Debug)]
pub(crate) struct Logind {
    proxy: ManagerProxy<'static>,
    changes: PropertyStream<'static, String>,
}

impl PollNext for Logind {
    type Item = Result<(), Source>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_changed(cx).map(Some)
    }
}

impl Logind {
    /// Starts following `BlockInhibited` on `bus`, the system bus.
    pub(crate) async fn connect(bus: &Bus) -> Result<Self, Source> {
        let proxy = ManagerProxy::new(bus.connection()).await?;
        let changes = proxy.receive_block_inhibited_changed().await;
        Ok(Self { proxy, changes })
    }

    /// Ready when `BlockInhibited` changes; `Err` when the stream ended: the bus or logind is
    /// gone. `Pending` keeps the waker with the stream.
    pub(crate) fn poll_changed(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Source>> {
        Pin::new(&mut self.changes).poll_next(cx).map(|changed| {
            changed
                .map(drop)
                .ok_or_else(|| "logind's stream ended".into())
        })
    }

    /// The locks that block `idle` now and count for the user `uid`: one row per holder logind
    /// lists whose account is `uid`, root or a system's, at most [`MAX_HELD`], or one row named
    /// `logind` when `BlockInhibited` has `idle` but the list names no holder at all. Locks of
    /// other accounts make no row: any local account may take one, and it would keep this
    /// session from locking.
    pub(crate) async fn blocking(&self, uid: u32) -> Result<Vec<Inhibitor>, Source> {
        if !names_idle(&self.proxy.block_inhibited().await?) {
            return Ok(Vec::new());
        }
        let listed = self.proxy.list_inhibitors().await?;
        let mut holders = listed
            .into_iter()
            .filter(|(what, _who, _why, mode, ..)| mode == "block" && names_idle(what))
            .peekable();
        if holders.peek().is_none() {
            return Ok(vec![Inhibitor {
                application: "logind".into(),
                reason: String::new(),
                source: InhibitorSource::Logind,
            }]);
        }
        Ok(holders
            .filter(|(.., holder, _pid)| counts(*holder, uid))
            .take(MAX_HELD)
            .map(|(_what, who, why, ..)| Inhibitor {
                application: bounded_line(who, MAX_TEXT),
                reason: bounded_line(why, MAX_TEXT),
                source: InhibitorSource::Logind,
            })
            .collect())
    }
}

/// This process's session, and its `LockedHint`: whether the shell's lock screen is up.
#[derive(Debug)]
pub(crate) struct LockedHint {
    proxy: SessionProxy<'static>,
    changes: PropertyStream<'static, bool>,
}

impl LockedHint {
    /// Finds the session on `bus` and starts following its `LockedHint`.
    pub(crate) async fn follow(bus: &Bus) -> Result<Self, Source> {
        let path = own_session(bus).await?;
        let proxy = SessionProxy::builder(bus.connection())
            .path(path)
            .build()
            .await?;
        let changes = proxy.receive_locked_hint_changed().await;
        Ok(Self { proxy, changes })
    }

    /// The hint now.
    pub(crate) async fn get(&self) -> Result<bool, Source> {
        Ok(self.proxy.locked_hint().await?)
    }

    /// Ready when `LockedHint` changes; `Err` when the stream ended.
    pub(crate) fn poll_changed(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Source>> {
        Pin::new(&mut self.changes).poll_next(cx).map(|changed| {
            changed
                .map(drop)
                .ok_or_else(|| "logind's stream ended".into())
        })
    }
}

/// Whether a lock held by the account `holder` counts for the user `uid`.
fn counts(holder: u32, uid: u32) -> bool {
    holder == uid || holder < FIRST_LOGIN_UID
}

/// Whether a colon-separated `what` (`sleep:idle`) includes `idle`.
fn names_idle(what: &str) -> bool {
    what.split(':').any(|word| word == "idle")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_counts_for_its_own_user_root_and_the_system() {
        assert!(counts(1000, 1000));
        assert!(counts(0, 1000));
        assert!(counts(998, 1000));
        assert!(counts(1001, 1001));
        assert!(!counts(1001, 1000));
        assert!(!counts(65_534, 1000));
    }

    #[test]
    fn idle_is_found_among_the_colon_separated_words() {
        assert!(names_idle("idle"));
        assert!(names_idle("sleep:idle:shutdown"));
        assert!(!names_idle(""));
        assert!(!names_idle("sleep:shutdown"));
        assert!(!names_idle("idles"));
    }
}
