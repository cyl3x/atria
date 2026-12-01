//! Calls a handler starts without waiting for them: [`Calls`] runs each on a task of its own and
//! keeps the calls to one target in order.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::task::{self, AbortHandle, JoinSet};

use crate::metrics::Out;

/// The payload of a panic.
pub(super) type Panic = Box<dyn Any + Send>;

/// What an actor keeps of the calls its handlers started: a [`JoinSet`] whose results the actor
/// takes with [`next`](Self::next), and an order per target.
///
/// A call that waits for a reply (a D-Bus call, up to its 5 s limit) must not hold up the actor
/// that serves the signals and the other actions. At most one call per target is in flight; a
/// call for a target that has one in flight waits, and a newer call replaces the one that waits
/// (an absolute write supersedes the write before it), so a target always ends at the last value
/// asked.
/// Calls to different targets run at once. Dropping this aborts the calls in flight.
pub(super) struct Calls<K, T> {
    running: JoinSet<T>,
    /// The target of each call in flight, and the number of its start.
    in_flight: HashMap<task::Id, (K, u64)>,
    /// The calls out, in flight or waiting, by their start: what a wait for quiet looks at.
    out: Arc<Out>,
    /// Each target with a call in flight, and the call that waits for it, if any.
    targets: HashMap<K, Option<Waiting>>,
}

/// A call whose task is spawned and held at its gate until the call before it has ended.
struct Waiting {
    id: task::Id,
    start: u64,
    go: oneshot::Sender<()>,
    abort: AbortHandle,
}

impl<K, T> fmt::Debug for Calls<K, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Calls")
            .field("tasks", &self.running.len())
            .finish_non_exhaustive()
    }
}

impl<K, T> Default for Calls<K, T> {
    fn default() -> Self {
        Self {
            running: JoinSet::new(),
            in_flight: HashMap::new(),
            out: Arc::default(),
            targets: HashMap::new(),
        }
    }
}

impl<K, T> Calls<K, T>
where
    K: Clone + Eq + Hash + 'static,
    T: Send + 'static,
{
    /// Whether a call is in flight or waits.
    pub(super) fn is_out(&self) -> bool {
        !self.running.is_empty()
    }

    /// The calls out, which the actor looks at while a call's result is awaited.
    pub(super) fn out(&self) -> Arc<Out> {
        Arc::clone(&self.out)
    }

    /// Runs `call` as the latest call to `target`: at once when `target` has none in flight, else
    /// after the one in flight, replacing the call that waited.
    ///
    /// Must be called inside a tokio runtime.
    pub(super) fn submit(&mut self, target: K, call: impl Future<Output = T> + Send + 'static) {
        let start = self.out.start();
        if let Some(waiting) = self.targets.get_mut(&target) {
            if let Some(replaced) = waiting.take() {
                replaced.abort.abort();
                self.out.end(replaced.start);
            }
            let (go, gate) = oneshot::channel::<()>();
            let handle = self.running.spawn(async move {
                if gate.await.is_err() {
                    // the gate is dropped only with the calls, which aborts this task as well
                    std::future::pending::<()>().await;
                }
                call.await
            });
            *waiting = Some(Waiting {
                id: handle.id(),
                start,
                go,
                abort: handle,
            });
        } else {
            let handle = self.running.spawn(call);
            self.in_flight.insert(handle.id(), (target.clone(), start));
            self.targets.insert(target, None);
        }
    }

    /// Waits for the next call to end and returns its target and result; the call waiting for
    /// that target starts. `None` when no call is in flight. A call that panicked frees its
    /// target and returns the panic's payload instead of a result. Cancel-safe.
    pub(super) async fn next(&mut self) -> Option<(K, Result<T, Panic>)> {
        loop {
            let (id, done) = match self.running.join_next_with_id().await? {
                Ok((id, done)) => (id, Ok(done)),
                Err(error) => {
                    let id = error.id();
                    match error.try_into_panic() {
                        Ok(payload) => (id, Err(payload)),
                        Err(error) => (id, Err(Box::new(error.to_string()) as Panic)),
                    }
                }
            };
            // a call that was replaced while it waited is not in flight
            let Some((target, start)) = self.in_flight.remove(&id) else {
                continue;
            };
            self.out.end(start);
            if let Some(waiting) = self.targets.remove(&target).flatten() {
                // a send fails only for a task that has ended, which the set reports next
                waiting.go.send(()).unwrap_or_default();
                self.in_flight
                    .insert(waiting.id, (target.clone(), waiting.start));
                self.targets.insert(target.clone(), None);
            }
            return Some((target, done));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::oneshot;
    use tokio::time::{sleep, timeout};

    use super::*;

    /// The result of a call, with a panic as its message.
    fn finished<K, T>(next: Option<(K, Result<T, Panic>)>) -> Option<(K, Result<T, ()>)> {
        next.map(|(key, result)| (key, result.map_err(|_panic| ())))
    }

    #[tokio::test]
    async fn a_target_ends_at_the_last_call_even_when_the_first_is_slow() {
        let mut calls = Calls::<&str, u32>::default();
        for (value, delay) in [(1, 50), (2, 0)] {
            calls.submit("panel", async move {
                sleep(Duration::from_millis(delay)).await;
                value
            });
        }
        assert_eq!(finished(calls.next().await), Some(("panel", Ok(1))));
        assert_eq!(finished(calls.next().await), Some(("panel", Ok(2))));
        assert!(calls.next().await.is_none());
    }

    #[tokio::test]
    async fn a_newer_call_replaces_the_one_that_waits() {
        let mut calls = Calls::<&str, u32>::default();
        for value in 1..=4 {
            calls.submit("panel", async move {
                sleep(Duration::from_millis(10)).await;
                value
            });
        }
        assert_eq!(finished(calls.next().await), Some(("panel", Ok(1))));
        assert_eq!(finished(calls.next().await), Some(("panel", Ok(4))));
        assert!(calls.next().await.is_none());
    }

    #[tokio::test]
    async fn targets_run_at_once() {
        let mut calls = Calls::<&str, &str>::default();
        let (release, held) = oneshot::channel::<()>();
        calls.submit("slow", async move {
            held.await.unwrap_or_default();
            "slow"
        });
        calls.submit("quick", async { "quick" });
        assert_eq!(finished(calls.next().await), Some(("quick", Ok("quick"))));
        release.send(()).unwrap();
        assert_eq!(finished(calls.next().await), Some(("slow", Ok("slow"))));
    }

    #[tokio::test]
    async fn a_call_that_panicked_frees_its_target() {
        let mut calls = Calls::<&str, u32>::default();
        calls.submit("panel", async { panic!("a call that fails") });
        calls.submit("panel", async { 2 });
        assert_eq!(finished(calls.next().await), Some(("panel", Err(()))));
        assert_eq!(finished(calls.next().await), Some(("panel", Ok(2))));
        calls.submit("panel", async { 3 });
        assert_eq!(finished(calls.next().await), Some(("panel", Ok(3))));
    }

    #[tokio::test]
    async fn dropping_the_calls_aborts_those_in_flight() {
        let (alive, watcher) = oneshot::channel::<()>();
        let mut calls = Calls::<&str, ()>::default();
        calls.submit("panel", async move {
            let _alive = alive;
            std::future::pending::<()>().await;
        });
        sleep(Duration::from_millis(10)).await;
        drop(calls);
        assert!(
            timeout(Duration::from_secs(1), watcher).await.is_ok(),
            "the call kept running"
        );
    }

    #[tokio::test]
    async fn nothing_in_flight_is_none_at_once() {
        let mut calls = Calls::<&str, u32>::default();
        assert!(calls.next().await.is_none());
    }
}
