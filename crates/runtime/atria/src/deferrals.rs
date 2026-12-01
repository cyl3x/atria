//! IPC calls whose handler answered later (`Ipc.defer`): which calls wait, whose window deferred
//! each, and the answer once it comes. UI thread only.
//!
//! A deferral ends by an answer (`Ipc.reply`, `Ipc.fail`), by its window going away, by its client
//! leaving, or because the call it belongs to failed. Nothing here blocks: the IPC server holds the
//! connection, and this holds the way back to it.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

use atria_framework::ipc::Pending;
use atria_ipc::{ErrorCode, Response};
use tracing::debug;

/// The calls that wait for an answer. Clones share them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Deferrals(Rc<RefCell<State>>);

#[derive(Debug, Default)]
struct State {
    last_id: i64,
    last_scope: u64,
    /// The ids deferred since [`Deferrals::arm`]; `None` while no call that can wait is being
    /// handled.
    armed: Option<Vec<i64>>,
    waiting: HashMap<i64, Entry>,
}

#[derive(Debug)]
struct Entry {
    scope: u64,
    /// Where the answer goes, once the server has handed it over.
    pending: Option<Pending>,
    /// An answer that came before `pending` did: a handler that defers and replies in one go.
    early: Option<Response>,
}

impl Deferrals {
    /// A window's share: the calls its handlers defer end with it, when the returned [`Scope`]
    /// drops.
    pub(crate) fn scope(&self) -> Scope {
        let mut state = self.0.borrow_mut();
        state.last_scope += 1;
        Scope {
            id: state.last_scope,
            deferrals: Rc::downgrade(&self.0),
        }
    }

    /// Starts a call that can wait: handlers that run until [`take`](Self::take) may defer it.
    pub(crate) fn arm(&self) {
        self.0.borrow_mut().armed = Some(Vec::new());
    }

    /// Ends [`arm`](Self::arm) and returns what the handlers deferred, in order.
    pub(crate) fn take(&self) -> Vec<i64> {
        self.0.borrow_mut().armed.take().unwrap_or_default()
    }

    /// `Ipc.defer` in the window of `scope`: the id of the call being handled, 0 when none can
    /// wait.
    pub(crate) fn defer(&self, scope: u64) -> i64 {
        let mut state = self.0.borrow_mut();
        if state.armed.is_none() {
            debug!("a handler deferred a call that nobody waits for");
            return 0;
        }
        state.last_id += 1;
        let id = state.last_id;
        if let Some(armed) = state.armed.as_mut() {
            armed.push(id);
        }
        state.waiting.insert(
            id,
            Entry {
                scope,
                pending: None,
                early: None,
            },
        );
        id
    }

    /// Gives call `id` the way back to its client, and answers it at once when its answer came
    /// first. An `id` that isn't waiting drops `pending` unanswered.
    pub(crate) fn attach(&self, id: i64, pending: Pending) {
        let early = {
            let mut state = self.0.borrow_mut();
            let Some(entry) = state.waiting.get_mut(&id) else {
                return;
            };
            let early = entry.early.take();
            if early.is_none() {
                entry.pending = Some(pending);
                return;
            }
            state.waiting.remove(&id);
            early
        };
        if let Some(response) = early {
            pending.send(response);
        }
    }

    /// Answers call `id`. An id that isn't waiting (answered, cancelled, never deferred) is
    /// ignored.
    pub(crate) fn answer(&self, id: i64, response: Response) {
        let pending = {
            let mut state = self.0.borrow_mut();
            let Some(entry) = state.waiting.get_mut(&id) else {
                debug!(id, "an answer for a call that isn't waiting");
                return;
            };
            let Some(pending) = entry.pending.take() else {
                entry.early = Some(response);
                return;
            };
            state.waiting.remove(&id);
            pending
        };
        pending.send(response);
    }

    /// Stops waiting for `id` without answering: its client left, its call failed, or another
    /// deferral of the same call came first.
    pub(crate) fn forget(&self, id: i64) {
        self.0.borrow_mut().waiting.remove(&id);
    }

    /// How many calls wait.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.borrow().waiting.len()
    }
}

/// A window's deferrals; dropping it answers the calls it deferred, once handed their client's
/// way back ([`Deferrals::attach`]), with an error.
#[derive(Debug)]
pub(crate) struct Scope {
    id: u64,
    deferrals: Weak<RefCell<State>>,
}

impl Scope {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let Some(state) = self.deferrals.upgrade() else {
            return;
        };
        let ended: Vec<Entry> = {
            let mut state = state.borrow_mut();
            let ids: Vec<i64> = state
                .waiting
                .iter()
                .filter(|(_, entry)| entry.scope == self.id)
                .map(|(&id, _)| id)
                .collect();
            ids.iter()
                .filter_map(|id| state.waiting.remove(id))
                .collect()
        };
        for entry in ended {
            if let Some(pending) = entry.pending {
                pending.send(Response::error(
                    ErrorCode::HandlerFailed,
                    "the window that deferred the call went away",
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn ok(value: &str) -> Response {
        Response::value(Some(value.into()))
    }

    #[test]
    fn nothing_waits_unless_the_call_can() {
        let deferrals = Deferrals::default();
        let scope = deferrals.scope();
        assert_eq!(deferrals.defer(scope.id()), 0);
        assert_eq!(deferrals.len(), 0);
        deferrals.arm();
        let id = deferrals.defer(scope.id());
        assert_ne!(id, 0);
        assert_eq!(deferrals.take(), vec![id]);
        assert_eq!(deferrals.defer(scope.id()), 0);
    }

    #[test]
    fn an_answer_reaches_the_client_once() {
        let deferrals = Deferrals::default();
        let scope = deferrals.scope();
        deferrals.arm();
        let id = deferrals.defer(scope.id());
        deferrals.take();
        let (pending, mut client) = Pending::detached();
        deferrals.attach(id, pending);
        deferrals.answer(id, ok("DP-1"));
        assert_eq!(client.try_recv().unwrap(), ok("DP-1"));
        // a second answer finds nothing waiting
        deferrals.answer(id, ok("again"));
        assert_eq!(deferrals.len(), 0);
    }

    #[test]
    fn an_answer_before_the_attachment_is_kept() {
        let deferrals = Deferrals::default();
        let scope = deferrals.scope();
        deferrals.arm();
        let id = deferrals.defer(scope.id());
        deferrals.take();
        deferrals.answer(id, ok("at once"));
        let (pending, mut client) = Pending::detached();
        deferrals.attach(id, pending);
        assert_eq!(client.try_recv().unwrap(), ok("at once"));
        assert_eq!(deferrals.len(), 0);
    }

    #[test]
    fn a_window_going_away_answers_with_an_error() {
        let deferrals = Deferrals::default();
        let kept = deferrals.scope();
        let going = deferrals.scope();
        deferrals.arm();
        let mine = deferrals.defer(going.id());
        let theirs = deferrals.defer(kept.id());
        deferrals.take();
        let (pending, mut mine_client) = Pending::detached();
        deferrals.attach(mine, pending);
        let (pending, mut their_client) = Pending::detached();
        deferrals.attach(theirs, pending);
        drop(going);
        assert_matches!(
            mine_client.try_recv().unwrap(),
            Response::Error { message, .. } if message.contains("went away")
        );
        // the other window's call still waits, and a late answer for the first does nothing
        assert!(their_client.try_recv().is_err());
        deferrals.answer(mine, ok("late"));
        deferrals.answer(theirs, ok("fine"));
        assert_eq!(their_client.try_recv().unwrap(), ok("fine"));
    }

    #[test]
    fn a_client_that_left_is_forgotten() {
        let deferrals = Deferrals::default();
        let scope = deferrals.scope();
        deferrals.arm();
        let id = deferrals.defer(scope.id());
        deferrals.take();
        deferrals.forget(id);
        assert_eq!(deferrals.len(), 0);
        deferrals.answer(id, ok("nobody"));
    }
}
