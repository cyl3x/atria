//! What logind tells the session to do: lock (`loginctl lock-session`), and get ready to sleep.
//! Its other signal, `Unlock`, is not listened to: only a method's authentication unlocks.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::PollNext;
use atria_dbus::{Bus, own_session};
use futures_core::Stream;
use tokio::sync::watch;
use zbus::OwnedFd;
use zbus::proxy::CacheProperties;
use zbus_systemd::login1::{LockStream, ManagerProxy, PrepareForSleepStream, SessionProxy};

/// How long a `SetLockedHint` call may take before it is given up on.
const HINT_TIMEOUT: Duration = Duration::from_secs(5);

/// A boxed error, which keeps zbus's and atria-dbus's types out of the service's signatures.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync>;

/// Something logind asked of this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    /// Lock the session.
    Lock,
    /// The machine is about to sleep: lock first, then let go of the delay inhibitor once the lock
    /// is on screen.
    Sleeping,
    /// The machine woke up: take the inhibitor again.
    Resumed,
}

/// The session's `Lock` signal and the manager's `PrepareForSleep`, and the delay inhibitor that
/// makes logind wait for the lock before it suspends.
pub(crate) struct Logind {
    manager: ManagerProxy<'static>,
    lock: LockStream,
    sleep: PrepareForSleepStream,
    inhibitor: Option<OwnedFd>,
    /// The hint to set; a task sends it to logind, so that the lock never waits for the call.
    hint: watch::Sender<bool>,
}

impl std::fmt::Debug for Logind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Logind")
            .field("inhibiting", &self.inhibitor.is_some())
            .finish_non_exhaustive()
    }
}

impl Logind {
    /// Connects to the bus at `address`, finds this process's session, subscribes to the signals,
    /// and takes the sleep inhibitor.
    pub(crate) async fn connect(address: &str) -> Result<Self, Source> {
        let bus = Bus::connect(address).await?;
        let session = own_session(&bus).await?;
        let session = SessionProxy::builder(bus.connection())
            .path(session)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let manager = ManagerProxy::builder(bus.connection())
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let (hint, wanted) = watch::channel(false);
        tokio::spawn(send_hints(session.clone(), wanted));
        let mut logind = Self {
            lock: session.receive_lock().await?,
            sleep: manager.receive_prepare_for_sleep().await?,
            manager,
            inhibitor: None,
            hint,
        };
        logind.inhibit().await;
        Ok(logind)
    }

    /// The next event; `None` when the connection ended. The waker is kept in the streams.
    pub(crate) fn poll_event(&mut self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        if let Poll::Ready(signal) = Pin::new(&mut self.lock).poll_next(cx) {
            return Poll::Ready(signal.map(|_| Event::Lock));
        }
        if let Poll::Ready(signal) = Pin::new(&mut self.sleep).poll_next(cx) {
            return Poll::Ready(signal.map(|signal| {
                // a signal that isn't the documented bool counts as a wake-up: no lock
                match signal.args() {
                    Ok(args) if *args.start() => Event::Sleeping,
                    _ => Event::Resumed,
                }
            }));
        }
        Poll::Pending
    }

    /// Takes the delay inhibitor, if it isn't held: logind then waits until it's released, at most
    /// its `InhibitDelayMaxSec`, before it suspends. Without it, the machine sleeps unlocked.
    pub(crate) async fn inhibit(&mut self) {
        if self.inhibitor.is_some() {
            return;
        }
        let taken = self
            .manager
            .inhibit(
                "sleep".to_owned(),
                "atria".to_owned(),
                "Locking the session before it sleeps".to_owned(),
                "delay".to_owned(),
            )
            .await;
        match taken {
            Ok(fd) => self.inhibitor = Some(fd),
            Err(error) => tracing::error!(
                error = &error as &dyn std::error::Error,
                "no sleep inhibitor: the machine may sleep before the session is locked"
            ),
        }
    }

    /// Sets the session's `LockedHint` to `locked`, which apps read as the session being locked.
    /// Returns at once: the call is made by a task, in order, and a refusal is only logged.
    pub(crate) fn set_locked_hint(&self, locked: bool) {
        self.hint.send_replace(locked);
    }

    /// Lets go of the inhibitor, so logind can go on.
    pub(crate) fn release(&mut self) {
        self.inhibitor = None;
    }
}

/// Calls `SetLockedHint` with each value `wanted` takes, the latest one when several arrive while
/// a call is under way. Ends with the run, when the sender is dropped. A failure is a warning
/// once per run: apps then miss the lock, which is no reason to stop locking.
async fn send_hints(session: SessionProxy<'static>, mut wanted: watch::Receiver<bool>) {
    let mut warned = false;
    while wanted.changed().await.is_ok() {
        let locked = *wanted.borrow_and_update();
        let call = tokio::time::timeout(HINT_TIMEOUT, session.set_locked_hint(locked)).await;
        let error: Source = match call {
            Ok(Ok(())) => continue,
            Ok(Err(error)) => Box::new(error),
            Err(elapsed) => Box::new(elapsed),
        };
        if !std::mem::replace(&mut warned, true) {
            tracing::warn!(
                error = error.as_ref() as &dyn std::error::Error,
                "logind refused LockedHint: apps that follow it won't see the lock"
            );
        }
    }
}

/// `None` is the connection ended, which the handler takes as an item.
impl PollNext for Logind {
    type Item = Option<Event>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_event(cx).map(Some)
    }
}
