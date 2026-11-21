use std::any::{Any, TypeId, type_name};
use std::fmt::{self, Debug};
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::Availability;
use atria_core::actor::{ActionKind, ActionType, Actor};
use atria_core::definition::{AttemptKey, AttemptStatus, AttemptValue, Callback, Service};
use atria_core::runtime::{Attempts, Began, BoxedAction, Local, Mailbox, Spawned};
use tokio::sync::{Notify, watch};
use tokio::time::timeout;

/// How long a test waits for something before it fails: at once on a paused clock, after a minute
/// in real time.
pub const PATIENCE: Duration = Duration::from_secs(60);

/// Waits until the value `receiver` holds passes `check` and returns it; fails the test after
/// [`PATIENCE`], printing the last value.
///
/// Works on a paused tokio clock: the wait auto-advances it.
///
/// # Panics
///
/// When the value never passes `check`, or its sender is gone.
pub async fn until<T: Clone + Debug>(
    receiver: &mut watch::Receiver<T>,
    check: impl Fn(&T) -> bool,
) -> T {
    timeout(PATIENCE, async {
        loop {
            // the borrow ends before the await: a sender waits for it
            let value = receiver.borrow_and_update().clone();
            if check(&value) {
                return value;
            }
            receiver.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the value never matched: {:#?}", receiver.borrow().clone()))
}

/// An actor run on the current `LocalSet`, as the services thread runs it. Dereferences to its
/// [`Spawned`]: the mailbox, the snapshot, the availability and the events.
pub struct Running<S: Actor> {
    local: Local<S>,
    /// Woken when a key `call` watches changes in the attempts' table.
    changed: Arc<Notify>,
    /// The keys `call` has begun, which the table wakes `changed` for.
    called: Arc<Mutex<Vec<AttemptKey>>>,
}

impl<S: Actor> Debug for Running<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Running").finish_non_exhaustive()
    }
}

impl<S: Actor> Deref for Running<S> {
    type Target = Spawned<S>;

    fn deref(&self) -> &Spawned<S> {
        &self.local.spawned
    }
}

impl<S: Actor> DerefMut for Running<S> {
    fn deref_mut(&mut self) -> &mut Spawned<S> {
        &mut self.local.spawned
    }
}

impl<S: Actor> Running<S> {
    /// Starts the actor for `config` on the current `LocalSet`.
    ///
    /// # Panics
    ///
    /// Outside a `LocalSet`.
    #[must_use]
    pub fn start(config: S::Config) -> Self {
        let changed = Arc::new(Notify::new());
        let attempts = Attempts::new(S::WAIT, {
            let changed = Arc::clone(&changed);
            Arc::new(move || changed.notify_one())
        });
        Self {
            local: Local::start_with(config, attempts),
            changed,
            called: Arc::default(),
        }
    }

    /// The attempt `key` once `reached` holds of it, waiting for the table to change.
    ///
    /// # Panics
    ///
    /// When it isn't reached within [`PATIENCE`].
    pub async fn attempt_until(
        &self,
        key: &AttemptKey,
        reached: impl Fn(&AttemptValue) -> bool,
    ) -> AttemptValue {
        timeout(PATIENCE, async {
            loop {
                let changed = self.changed.notified();
                // the table wakes once per drain, as the UI drains it
                self.local.spawned.attempts.take_dirty();
                let value = self.local.spawned.attempts.read(key);
                if reached(&value) {
                    return value;
                }
                changed.await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the attempt never got there: {:?}",
                self.local.spawned.attempts.read(key)
            )
        })
    }

    /// The attempt `key` once it has ended, `done` or `failed`.
    ///
    /// # Panics
    ///
    /// When it doesn't end within [`PATIENCE`].
    pub async fn attempt_ended(&self, key: &AttemptKey) -> AttemptValue {
        self.attempt_until(key, |value| {
            matches!(value.status, AttemptStatus::Done | AttemptStatus::Failed)
        })
        .await
    }

    /// Waits until the availability equals `wanted`.
    ///
    /// # Panics
    ///
    /// When it doesn't within [`PATIENCE`].
    pub async fn reach(&mut self, wanted: &Availability) {
        until(&mut self.availability, |availability| {
            availability == wanted
        })
        .await;
    }

    /// Waits until the service is [`Availability::Available`].
    ///
    /// # Panics
    ///
    /// As [`reach`](Self::reach).
    pub async fn until_available(&mut self) {
        self.reach(&Availability::Available).await;
    }

    /// Waits until the service is [`Availability::Unavailable`] and returns that availability.
    ///
    /// # Panics
    ///
    /// When it isn't within [`PATIENCE`].
    pub async fn until_unavailable(&mut self) -> Availability {
        until(&mut self.availability, |availability| {
            matches!(availability, Availability::Unavailable { .. })
        })
        .await
    }

    /// Waits until the actor has handled everything sent before and everything else that was
    /// ready, and waits for more ([`Mailbox::settled`](atria_core::runtime::Mailbox::settled)).
    ///
    /// # Panics
    ///
    /// When it doesn't within [`PATIENCE`]: the service isn't running.
    pub async fn settled(&self) {
        timeout(PATIENCE, self.local.spawned.mailbox.settled())
            .await
            .unwrap_or_else(|_| panic!("the actor never settled: is it running?"));
    }

    /// The next event, which must be an `E`; it may still come after the state that caused it.
    ///
    /// # Panics
    ///
    /// When none comes within [`PATIENCE`], or it is of another type.
    pub async fn event<E: Any>(&mut self) -> E {
        let event = timeout(PATIENCE, self.local.spawned.events.next())
            .await
            .unwrap_or_else(|_| panic!("no `{}` came", type_name::<E>()))
            .unwrap_or_else(|| panic!("the actor ended before a `{}`", type_name::<E>()));
        *event
            .downcast::<E>()
            .unwrap_or_else(|_| panic!("the next event isn't a `{}`", type_name::<E>()))
    }

    /// Fails if the actor emitted an event, once it has handled everything that came before
    /// ([`settled`](Self::settled)): for "nothing happened" without a fixed sleep.
    ///
    /// # Panics
    ///
    /// When an event waits, or the actor doesn't settle.
    pub async fn no_event(&mut self) {
        self.settled().await;
        assert!(
            self.local.spawned.events.try_next().is_none(),
            "an unexpected event"
        );
    }

    /// Stops the actor and waits until it has.
    pub async fn shutdown(self) {
        self.local.shutdown().await;
    }
}

impl<S: Service> Running<S> {
    /// Calls `action` as a window does: begins its attempt (or the one it reports through), and
    /// sends it with the call. Returns the attempt's key, to read with
    /// [`attempt_ended`](Self::attempt_ended). A call that joins an attempt under way sends
    /// nothing, as a window's call doesn't.
    ///
    /// # Panics
    ///
    /// When no global of the service has the action, or the action has no attempt.
    pub fn call<A: Callback + ActionType>(&self, action: A) -> AttemptKey {
        self.caller().call(action)
    }

    /// What calls actions of this actor, apart from the `Running`: for a helper that sends
    /// calls itself, such as a driver that turns commands into actions.
    #[must_use]
    pub fn caller(&self) -> Caller<S> {
        Caller {
            mailbox: self.local.spawned.mailbox.clone(),
            attempts: Arc::clone(&self.local.spawned.attempts),
            called: Arc::clone(&self.called),
        }
    }
}

/// What calls the actions of an actor as a window does ([`Running::caller`]).
pub struct Caller<S: Actor> {
    mailbox: Mailbox<S>,
    attempts: Arc<Attempts>,
    called: Arc<Mutex<Vec<AttemptKey>>>,
}

impl<S: Actor> Debug for Caller<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Caller").finish_non_exhaustive()
    }
}

impl<S: Service> Caller<S> {
    /// As [`Running::call`].
    ///
    /// # Panics
    ///
    /// When no global of the service has the action, or the action has no attempt.
    pub fn call<A: Callback + ActionType>(&self, action: A) -> AttemptKey {
        let (name, target) = match (A::ATTEMPT, A::FEEDS) {
            (Some(attempt), _) => (A::NAME, attempt.target),
            (None, Some(feed)) => (feed.action, feed.target),
            (None, None) => panic!("`{}` has no attempt to begin", A::NAME),
        };
        let definition = S::definition();
        let global = definition
            .globals
            .iter()
            .find(|global| {
                global
                    .actions
                    .iter()
                    .any(|known| known.type_id == TypeId::of::<A>())
            })
            .unwrap_or_else(|| panic!("no global of `{}` has `{}`", S::NAME, A::NAME));
        let values = action.to_values();
        let key = AttemptKey::of(global.name, name, &values, target);
        {
            // the table wakes a waiting test for the keys it watches
            let mut called = self.called.lock().unwrap_or_else(PoisonError::into_inner);
            called.push(key.clone());
            self.attempts.set_watched(&called);
        }
        let wanted = self.attempts.wanted(&values, target);
        let repeat = matches!(A::KIND, ActionKind::Command { repeat: true });
        if let Began::Started(call) | Began::Replaced(call) =
            self.attempts.begin(&key, wanted, repeat, true)
        {
            self.mailbox.send(BoxedAction::new(action).with_call(call));
        }
        key
    }
}
