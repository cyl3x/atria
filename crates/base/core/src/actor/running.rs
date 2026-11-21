//! The work items that run, as the last reconciliation left them: [`Running`] diffs a new
//! [`Work`] against them, polls them fairly, runs their handlers, and backs off an item whose
//! handler failed with [`Recovery::Backoff`].

use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::time::{Instant, Sleep, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::supervise::{Backoff, caught};
use super::work::{Due, Item, Work};
use super::{Actor, Ctx};
use crate::metrics::{Counters, WorkState, timed};
use crate::{Recover, Recovery, error_chain};

/// How long the work of a stopping actor gets to let go, all of it.
pub(super) const STOP_GRACE: Duration = Duration::from_secs(1);

/// A running item, with its backoff.
struct Slot<S: Actor> {
    item: Box<dyn Item<S>>,
    backoff: Backoff,
    /// While backing off: when it may go on.
    paused: Option<Pin<Box<Sleep>>>,
    /// Whether it waits to be started (again): at once, or once the pause has passed.
    unstarted: bool,
}

impl<S: Actor> Slot<S> {
    fn new(item: Box<dyn Item<S>>) -> Self {
        Self {
            item,
            backoff: Backoff::default(),
            paused: None,
            unstarted: true,
        }
    }

    /// Takes a handler's outcome: a [`Recovery::Backoff`] failure pauses this item alone, any
    /// other ends the run.
    fn settle(&mut self, outcome: Result<(), S::Error>, starting: bool) -> Result<(), S::Error> {
        match outcome {
            Ok(()) => {
                self.backoff.reset();
                Ok(())
            }
            Err(failure) if failure.recovery() == Recovery::Backoff => {
                let delay = self.backoff.next_delay();
                warn!(
                    item = self.item.name(),
                    error = error_chain(&failure),
                    retry_in = ?delay,
                    "work failed, backing off"
                );
                self.paused = Some(Box::pin(sleep(delay)));
                self.unstarted = starting || self.item.ended();
                Ok(())
            }
            Err(failure) => Err(failure),
        }
    }
}

/// Stops `item`; whether a stop handler ran.
async fn stop_item<S: Actor>(
    item: Box<dyn Item<S>>,
    actor: &mut S,
    ctx: &mut Ctx<S>,
    counters: &Counters,
) -> bool {
    let name = item.name();
    debug!(item = name, "work stops");
    match item.stop(actor, ctx) {
        Some(stopping) => {
            timed(counters, name, stopping).await;
            true
        }
        None => false,
    }
}

/// For each slot, the place of its item in `wanted`, `None` for one that leaves the work; and
/// `wanted` left with each item once, its last declaration's params at its first place.
///
/// A slot is matched against the item at the place after the last match first, so work whose
/// items keep their order costs one comparison per item; only an item that moved, came or went
/// costs a search. Only items no slot took can repeat one: each is compared with the rest.
fn diff<S: Actor>(
    slots: &[Slot<S>],
    wanted: &mut [Option<Box<dyn Item<S>>>],
) -> Vec<Option<usize>> {
    let mut of_slot = Vec::with_capacity(slots.len());
    let mut taken = vec![false; wanted.len()];
    let mut next = 0;
    for slot in slots {
        let fits = |place: usize| {
            taken.get(place) == Some(&false)
                && wanted
                    .get(place)
                    .and_then(Option::as_deref)
                    .is_some_and(|item| slot.item.same(item))
        };
        let found = if fits(next) {
            Some(next)
        } else {
            (0..wanted.len()).find(|&place| fits(place))
        };
        if let Some(place) = found {
            if let Some(taken) = taken.get_mut(place) {
                *taken = true;
            }
            next = place + 1;
        }
        of_slot.push(found);
    }
    for place in 0..wanted.len() {
        if taken.get(place) != Some(&false) {
            continue;
        }
        let Some(item) = wanted.get(place).and_then(Option::as_deref) else {
            continue;
        };
        let mut earlier = None;
        let mut later_taken = false;
        for (other_place, other) in wanted.iter().enumerate() {
            let Some(other) = other.as_deref() else {
                continue;
            };
            if other_place == place || !other.same(item) {
                continue;
            }
            if other_place < place {
                earlier = Some(other_place);
                break;
            }
            later_taken |= taken.get(other_place) == Some(&true);
        }
        if let Some(earlier) = earlier {
            // the later declaration's params, at the first place: a slot's, if one took it
            let later = wanted.get_mut(place).and_then(Option::take);
            if let Some(first) = wanted.get_mut(earlier) {
                *first = later;
            }
        } else if later_taken && let Some(item) = wanted.get_mut(place) {
            *item = None;
        }
    }
    of_slot
}

/// The items that run, in the order the work declared them.
pub(super) struct Running<S: Actor> {
    slots: Vec<Slot<S>>,
    /// Where the next poll starts, so every ready item gets its turn.
    next: usize,
    /// When the grace of the actor's stop ends, once a stop came while an item let go.
    stop_by: Option<Instant>,
    /// Whether an item came, went, started or paused since the counters last heard of the work.
    changed: bool,
}

impl<S: Actor> Default for Running<S> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            next: 0,
            stop_by: None,
            changed: false,
        }
    }
}

impl<S: Actor> Running<S> {
    /// Diffs `work` against what runs: gone items stop, kept ones take the new params in place
    /// (an update hook runs, or a restart for an item without one), new ones start. Whether a
    /// start, stop or update handler ran, which may have changed the state the work follows from.
    ///
    /// An item that restarts keeps its place and its backoff: one whose start keeps failing
    /// waits out its pause, whatever its params.
    ///
    /// A stop of the actor cuts a start or an update short, at once; a stop of an item that
    /// leaves the work goes on within the grace, as the stops at the end of the run do. Every
    /// slot whose stop hasn't begun stays in `self` for the end of the run.
    pub(super) async fn reconcile(
        &mut self,
        work: Work<S>,
        actor: &mut S,
        ctx: &mut Ctx<S>,
        counters: &Counters,
        stop: &CancellationToken,
    ) -> Result<bool, S::Error> {
        let mut wanted: Vec<Option<Box<dyn Item<S>>>> = work.items.into_iter().map(Some).collect();
        let mut of_slot = diff(&self.slots, &mut wanted);
        let mut ran = false;
        let mut updates = false;
        // first let go, then take: a held item whose key moved stops before its successor starts
        let mut index = 0;
        while let Some(found) = of_slot.get(index).copied() {
            let newer = found
                .and_then(|place| wanted.get_mut(place))
                .and_then(Option::take);
            let Some(newer) = newer else {
                of_slot.remove(index);
                let slot = self.slots.remove(index);
                self.changed = true;
                ran |= self.let_go(slot.item, actor, ctx, counters, stop).await;
                if stop.is_cancelled() {
                    return Ok(ran);
                }
                continue;
            };
            let Some(slot) = self.slots.get_mut(index) else {
                break;
            };
            if slot.item.restarts_for(&*newer) {
                let older = std::mem::replace(&mut slot.item, newer);
                slot.unstarted = true;
                self.changed = true;
                ran |= self.let_go(older, actor, ctx, counters, stop).await;
                if stop.is_cancelled() {
                    return Ok(ran);
                }
            } else {
                let took = slot.item.update(newer);
                self.changed |= took.changed;
                updates |= took.due;
            }
            index += 1;
        }
        self.changed |= updates;
        if updates {
            for slot in &mut self.slots {
                // one that waits to start again starts with the params it has then
                if slot.unstarted {
                    continue;
                }
                let name = slot.item.name();
                let Some(updating) = slot.item.apply(actor, ctx) else {
                    continue;
                };
                let Some(outcome) = stop
                    .run_until_cancelled(timed(counters, name, updating))
                    .await
                else {
                    return Ok(ran);
                };
                // a failed update starts the item again after its backoff
                slot.settle(outcome, true)?;
                self.changed |= slot.paused.is_some();
                ran = true;
            }
        }
        let before = self.slots.len();
        self.slots
            .extend(wanted.into_iter().flatten().map(Slot::new));
        self.changed |= self.slots.len() != before;
        for index in 0..self.slots.len() {
            // one that backs off starts once its pause has passed
            if self
                .slots
                .get(index)
                .is_some_and(|slot| slot.unstarted && slot.paused.is_none())
            {
                let starting = self.start(index, actor, ctx, counters);
                match stop.run_until_cancelled(starting).await {
                    Some(started) => ran |= started?,
                    None => return Ok(ran),
                }
            }
        }
        Ok(ran)
    }

    /// Stops `item`, which leaves the work: to its end, or, once the actor stops meanwhile,
    /// within the grace, which the stops at the end of the run then share.
    async fn let_go(
        &mut self,
        item: Box<dyn Item<S>>,
        actor: &mut S,
        ctx: &mut Ctx<S>,
        counters: &Counters,
        stop: &CancellationToken,
    ) -> bool {
        let name = item.name();
        let mut stopping = pin!(stop_item(item, actor, ctx, counters));
        tokio::select! {
            biased;
            ran = &mut stopping => return ran,
            () = stop.cancelled() => {}
        }
        let deadline = *self
            .stop_by
            .get_or_insert_with(|| Instant::now() + STOP_GRACE);
        if let Ok(ran) = timeout_at(deadline, stopping).await {
            ran
        } else {
            warn!(item = name, grace = ?STOP_GRACE, "the work didn't let go in time");
            true
        }
    }

    /// Starts the item at `index`; whether it had a start handler.
    async fn start(
        &mut self,
        index: usize,
        actor: &mut S,
        ctx: &mut Ctx<S>,
        counters: &Counters,
    ) -> Result<bool, S::Error> {
        let Some(slot) = self.slots.get_mut(index) else {
            return Ok(false);
        };
        debug!(item = slot.item.name(), "work starts");
        slot.unstarted = false;
        self.changed = true;
        let name = slot.item.name();
        let Some(starting) = slot.item.start(actor, ctx) else {
            return Ok(false);
        };
        let outcome = timed(counters, name, starting).await;
        let settled = slot.settle(outcome, true);
        self.changed |= slot.paused.is_some();
        settled.map(|()| true)
    }

    /// An item that is due, and what it's due for. The search starts after the item that was due
    /// last, so a busy item can't starve the ones after it.
    pub(super) fn poll(&mut self, actor: &mut S, cx: &mut Context<'_>) -> Poll<(usize, Due)> {
        let count = self.slots.len();
        for offset in 0..count {
            let index = (self.next + offset) % count;
            let Some(slot) = self.slots.get_mut(index) else {
                continue;
            };
            let mut due = None;
            if let Some(paused) = &mut slot.paused {
                if paused.as_mut().poll(cx).is_pending() {
                    continue;
                }
                slot.paused = None;
                self.changed = true;
                if slot.unstarted {
                    due = Some(Due::Start);
                }
            }
            if due.is_none() && slot.item.poll_ready(actor, cx).is_ready() {
                due = Some(Due::Fire);
            }
            if let Some(due) = due {
                self.next = index + 1;
                return Poll::Ready((index, due));
            }
        }
        Poll::Pending
    }

    /// Runs the due item's handler, or its start again.
    pub(super) async fn fire(
        &mut self,
        index: usize,
        due: Due,
        actor: &mut S,
        ctx: &mut Ctx<S>,
        counters: &Counters,
    ) -> Result<(), S::Error> {
        if due == Due::Start {
            return self.start(index, actor, ctx, counters).await.map(drop);
        }
        let Some(slot) = self.slots.get_mut(index) else {
            return Ok(());
        };
        let name = slot.item.name();
        let outcome = timed(counters, name, slot.item.fire(actor, ctx)).await;
        let settled = slot.settle(outcome, false);
        self.changed |= slot.paused.is_some();
        settled
    }

    /// Tells `counters` which items run now and how, when that changed since it last did.
    pub(super) fn publish(&mut self, counters: &Counters) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        counters.set_work(
            self.slots
                .iter()
                .map(|slot| WorkState {
                    item: slot.item.describe(),
                    state: if slot.paused.is_some() {
                        "backing off"
                    } else if slot.unstarted {
                        "starting"
                    } else {
                        "running"
                    }
                    .to_owned(),
                })
                .collect(),
        );
    }

    /// Each running item, as [`Work::described`] says it: for tests of the diff.
    #[cfg(test)]
    pub(super) fn described(&self) -> Vec<String> {
        self.slots.iter().map(|slot| slot.item.describe()).collect()
    }

    /// Stops every item, at the end of a run, in the order they were declared, within the grace:
    /// each stop that runs a hook gets a share of what is left of it, and a panic is its own, so
    /// a stop that hangs or panics costs the others none of theirs.
    pub(super) async fn stop_all(&mut self, actor: &mut S, ctx: &mut Ctx<S>, counters: &Counters) {
        self.changed = true;
        let deadline = self
            .stop_by
            .take()
            .unwrap_or_else(|| Instant::now() + STOP_GRACE);
        let mut hooks = self.slots.iter().filter(|slot| slot.item.stops()).count();
        while !self.slots.is_empty() {
            let slot = self.slots.remove(0);
            let name = slot.item.name();
            let share = if slot.item.stops() {
                let left = deadline.saturating_duration_since(Instant::now());
                let share = left / u32::try_from(hooks).unwrap_or(u32::MAX).max(1);
                hooks = hooks.saturating_sub(1);
                share
            } else {
                // its stop hands off and returns: no time of its own
                STOP_GRACE
            };
            match timeout(share, caught(stop_item(slot.item, actor, ctx, counters))).await {
                Ok(Ok(_ran)) => {}
                Ok(Err(message)) => warn!(item = name, panic = %message, "a stop panicked"),
                Err(_elapsed) => {
                    warn!(item = name, grace = ?share, "the work didn't let go in time");
                }
            }
        }
    }
}
