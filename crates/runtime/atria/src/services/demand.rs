//! What one window does with one global, which its service's demand is joined from: [`Use`].
//!
//! - **Reads:** the window's own copies of the read-tracked properties (rate-driven or watched)
//!   say whether a binding reads them (`has_dependents`). The copy is asked, never the common
//!   property, which has the readers of every window.
//! - **Probes:** each pure callback a binding calls with one argument set (a rate ask, a query or
//!   its attempt, an activity's probe) gets a probe property in the window that the call
//!   reads, so the probe has dependents while the binding lives. A query's binding runs again when
//!   its answer changes, through the probe. A probe nobody depends on is dropped when the window
//!   settles, so typing into a field grows nothing.
//!
//! A call or an action can hold a use counting while its window doesn't ([`Held`]): a handler
//! that reads a global of a hidden window finds it current, and a window that hides right after
//! an action still counts what the action waits for.
//!
//! A window settles after each frame it draws (a `Logic`, which never draws, after each command
//! and each frame of another window) and before each action it sends. What it counted then joins
//! its service's demand while the window counts: shown, or a `Logic`. A settle that finds what it
//! counted unchanged copies nothing, and a call finds its probe by its hash, so a `for` over many
//! rows that asks per row costs the same per row as one ask.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::rc::Rc;

use atria_core::definition::{
    Answer, AnyQuery, AttemptKey, AttemptValue, Demanded, Failed, PropertyId, TargetValue, Value,
};
use atria_framework::models::sync_rows;
use i_slint_core::Property;
use slint::{Model as _, VecModel};

/// A property a window's binding may read, with what a read counts as.
pub(crate) struct Read {
    /// The window's own copy.
    pub(crate) handle: Pin<Rc<Property<slint_interpreter::Value>>>,
    /// The property the read counts for.
    pub(crate) property: PropertyId,
    /// Whether this is the `has-…` property of the field `property`.
    pub(crate) presence: bool,
}

/// What an ask gives back: the answer, the answer's value, and for a list the model it is kept in.
pub(crate) type Asked = (
    Option<Answer>,
    Option<Rc<Value>>,
    Option<Rc<VecModel<slint_interpreter::Value>>>,
);

/// One argument set a binding calls a pure callback with, in a window at one scale.
struct Probe {
    callback: &'static str,
    arguments: Vec<Value>,
    /// The window's scale at the call; 0 for a callback that has no use for it.
    scale: f32,
    /// What the calling binding reads; its value only counts the answers.
    version: Pin<Rc<Property<u32>>>,
    count: u32,
    /// When it was made, among the use's probes: what it counted keeps the order of the calls.
    made: u64,
    /// For a query or its attempt: the ask the arguments stand for, parsed once.
    ask: Option<AnyQuery>,
    /// The answer the binding last got.
    last: Option<Answer>,
    /// `last` as a window sees it, made once: an image keeps its identity, so the texture isn't
    /// uploaded again while the answer stays.
    value: Option<Rc<Value>>,
    /// The model a list answer is kept in, so a `for` over it keeps the rows that stay.
    model: Option<Rc<VecModel<slint_interpreter::Value>>>,
    /// For a query's attempt: what the binding last got.
    attempt: Option<AttemptValue>,
    /// Whether the probe only keeps a model: it counts no call.
    quiet: bool,
}

/// How a query is: `waiting` while the service isn't available (its demand outlives the outage,
/// so it is answered when the service is back), then failed, answered, or `busy` until it is.
fn query_attempt(
    ask: Option<&AnyQuery>,
    answers: &HashMap<AnyQuery, Answer>,
    failures: &HashMap<AnyQuery, Failed>,
    available: bool,
) -> AttemptValue {
    if !available {
        return AttemptValue::WAITING;
    }
    let Some(ask) = ask else {
        return AttemptValue::BUSY;
    };
    if let Some(failed) = failures.get(ask) {
        return AttemptValue::failed(failed.clone());
    }
    if answers.contains_key(ask) {
        return AttemptValue::DONE;
    }
    AttemptValue::BUSY
}

/// What a window counted at its last settle.
#[derive(Debug, Default, PartialEq)]
struct Counted {
    reads: Vec<PropertyId>,
    presence: Vec<PropertyId>,
    calls: Vec<Call>,
}

/// A call a window counted: its callback, arguments and the window's scale.
type Call = (&'static str, Vec<Value>, f32);

/// What a hold on a use keeps counted while its window doesn't count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Held {
    /// Every read the use has, for a handler that reads what no binding of a hidden window has
    /// evaluated.
    All,
    /// What the use counted when it was held, for an action whose service answers later.
    Keep,
}

/// One window's use of one global. UI thread.
pub(crate) struct Use {
    /// The service's index in the registry.
    pub(crate) service: usize,
    /// The global.
    pub(crate) global: &'static str,
    reads: Vec<Read>,
    /// Whether each of `reads` had dependents at the last settle.
    reading: RefCell<Vec<bool>>,
    /// The probes, by the hash of their callback and arguments.
    probes: RefCell<HashMap<u64, Vec<Probe>>>,
    hasher: RandomState,
    /// The number the next probe is made with.
    made: Cell<u64>,
    /// Whether a probe was made since the last settle, or the window started counting: the
    /// next settle counts again.
    stale: Cell<bool>,
    counting: Cell<bool>,
    /// How many holds keep the use counting, and how many of them count every read.
    holds: Cell<u32>,
    holds_all: Cell<u32>,
    /// Whether a hold that counted every read ended in a window that counts: what it counted
    /// stays until a settle of the window as it will be drawn.
    handover: Cell<bool>,
    counted: RefCell<Counted>,
}

impl Use {
    /// The use of `global`, of the service at `service`, whose read-tracked properties are
    /// `reads`; it counts nothing until the window counts.
    pub(crate) fn new(service: usize, global: &'static str, reads: Vec<Read>) -> Self {
        Self {
            service,
            global,
            reading: RefCell::new(vec![false; reads.len()]),
            reads,
            probes: RefCell::default(),
            hasher: RandomState::new(),
            made: Cell::new(0),
            stale: Cell::new(false),
            counting: Cell::new(false),
            holds: Cell::new(0),
            holds_all: Cell::new(0),
            handover: Cell::new(false),
            counted: RefCell::default(),
        }
    }

    /// Makes the running binding depend on the probe of `callback` with `arguments`, made
    /// now if it isn't there: for an ask whose answer is the caller's own (a rate ask, an
    /// activity's probe).
    pub(crate) fn touch(&self, callback: &'static str, arguments: &[Value]) {
        let version = self.probe(callback, arguments, 0.0, || None, |_| {});
        version.as_ref().get();
    }

    /// As [`touch`](Self::touch), for a function that keeps properties read, called in a window
    /// at `scale`.
    pub(crate) fn touch_scaled(&self, callback: &'static str, arguments: &[Value], scale: f32) {
        let version = self.probe(callback, arguments, scale, || None, |_| {});
        version.as_ref().get();
    }

    /// As [`touch_scaled`](Self::touch_scaled), and for a function whose answer `is_list`, the
    /// model the rows are kept in. A function that reads nothing (`counts` false) makes a probe
    /// that counts no call.
    pub(crate) fn function_model(
        &self,
        callback: &'static str,
        arguments: &[Value],
        scale: f32,
        counts: bool,
        is_list: bool,
    ) -> Option<Rc<VecModel<slint_interpreter::Value>>> {
        let mut model = None;
        let version = self.probe(
            callback,
            arguments,
            scale,
            || None,
            |probe| {
                probe.quiet = !counts;
                if is_list {
                    model = Some(Rc::clone(
                        probe
                            .model
                            .get_or_insert_with(|| Rc::new(VecModel::default())),
                    ));
                }
            },
        );
        version.as_ref().get();
        model
    }

    /// Makes the running binding depend on the probe of the query `callback` with `arguments`,
    /// whose ask `parse` makes when the probe is new. Returns what the service's latest `answers`
    /// hold for it: the answer, its value (the same one while the answer stays) and, for a list,
    /// the probe's model.
    pub(crate) fn ask(
        &self,
        callback: &'static str,
        arguments: &[Value],
        scale: f32,
        parse: impl FnOnce() -> Option<AnyQuery>,
        answers: Option<&HashMap<AnyQuery, Answer>>,
    ) -> Asked {
        let mut found = (None, None, None);
        let version = self.probe(callback, arguments, scale, parse, |probe| {
            let latest = probe
                .ask
                .as_ref()
                .zip(answers)
                .and_then(|(ask, answers)| answers.get(ask))
                .cloned();
            if latest != probe.last {
                probe.value = None;
            }
            probe.last = latest;
            let value = probe.last.as_ref().map(|answer| {
                Rc::clone(
                    probe
                        .value
                        .get_or_insert_with(|| Rc::new(answer.to_value())),
                )
            });
            let model = matches!(value.as_deref(), Some(Value::List(_))).then(|| {
                Rc::clone(
                    probe
                        .model
                        .get_or_insert_with(|| Rc::new(VecModel::default())),
                )
            });
            found = (probe.last.clone(), value, model);
        });
        version.as_ref().get();
        found
    }

    /// Makes the running binding depend on the attempt of the query `callback` (its `-attempt`)
    /// calls with `arguments`, and returns it: from the query's answer or failure among
    /// `answers` and `failures`, `waiting` while the service isn't `available`.
    pub(crate) fn attempt_of_query(
        &self,
        callback: &'static str,
        arguments: &[Value],
        scale: f32,
        parse: impl FnOnce() -> Option<AnyQuery>,
        (answers, failures, available): (
            &HashMap<AnyQuery, Answer>,
            &HashMap<AnyQuery, Failed>,
            bool,
        ),
    ) -> AttemptValue {
        let mut found = AttemptValue::BUSY;
        let version = self.probe(callback, arguments, scale, parse, |probe| {
            let now = query_attempt(probe.ask.as_ref(), answers, failures, available);
            probe.attempt = Some(now.clone());
            found = now;
        });
        version.as_ref().get();
        found
    }

    /// Wakes the bindings that call the attempt `callback` of an action with the target `key`
    /// names: the attempt changed.
    pub(crate) fn wake_attempt(&self, callback: &'static str, key: &AttemptKey) {
        let mut woken = Vec::new();
        for probe in self.probes.borrow_mut().values_mut().flatten() {
            if probe.callback == callback
                && probe
                    .arguments
                    .iter()
                    .map(TargetValue::of)
                    .eq(key.target().iter().cloned())
            {
                probe.count = probe.count.wrapping_add(1);
                woken.push((Pin::clone(&probe.version), probe.count));
            }
        }
        for (version, count) in woken {
            version.as_ref().set(count);
        }
    }

    /// The probe of `callback` with `arguments`, made with the ask `parse` makes if it isn't
    /// there, after `update`.
    fn probe(
        &self,
        callback: &'static str,
        arguments: &[Value],
        scale: f32,
        parse: impl FnOnce() -> Option<AnyQuery>,
        update: impl FnOnce(&mut Probe),
    ) -> Pin<Rc<Property<u32>>> {
        let mut probes = self.probes.borrow_mut();
        let same = probes
            .entry(self.hasher.hash_one((callback, arguments, scale.to_bits())))
            .or_default();
        let found = same
            .iter()
            .position(|probe| is_call(probe, callback, arguments, scale));
        let at = found.unwrap_or_else(|| {
            let made = self.made.get();
            self.made.set(made.wrapping_add(1));
            self.stale.set(true);
            same.push(Probe {
                callback,
                arguments: arguments.to_vec(),
                scale,
                version: Rc::pin(Property::new(0)),
                count: 0,
                made,
                ask: parse(),
                last: None,
                value: None,
                model: None,
                attempt: None,
                quiet: false,
            });
            same.len() - 1
        });
        match same.get_mut(at) {
            Some(probe) => {
                update(probe);
                Pin::clone(&probe.version)
            }
            None => Rc::pin(Property::new(0)),
        }
    }

    /// After the service published `answers`: wakes the bindings whose query's answer changed.
    pub(crate) fn answers_changed(
        &self,
        answers: &HashMap<AnyQuery, Answer>,
        failures: &HashMap<AnyQuery, Failed>,
        available: bool,
    ) {
        let mut woken = Vec::new();
        let mut in_place = Vec::new();
        for probe in self.probes.borrow_mut().values_mut().flatten() {
            if let Some(held) = &probe.attempt {
                let now = query_attempt(probe.ask.as_ref(), answers, failures, available);
                if now != *held {
                    probe.attempt = Some(now);
                    probe.count = probe.count.wrapping_add(1);
                    woken.push((Pin::clone(&probe.version), probe.count));
                }
                continue;
            }
            let Some(ask) = &probe.ask else {
                continue;
            };
            let now = answers.get(ask);
            if now != probe.last.as_ref() {
                probe.last = now.cloned();
                // made before the old value goes, so an unchanged picture is found, not made again
                let value = now.map(|answer| Rc::new(answer.to_value()));
                if let (Some(value), Some(model)) = (&value, &probe.model)
                    && let Value::List(items) = &**value
                {
                    let rows: Vec<_> = items
                        .iter()
                        .map(|item| super::convert::to_slint(item, None))
                        .collect();
                    in_place.push((Rc::clone(model), rows));
                }
                probe.value = value;
                probe.count = probe.count.wrapping_add(1);
                woken.push((Pin::clone(&probe.version), probe.count));
            }
        }
        // outside the borrow and outside any binding: a row set here changes the row's item in
        // place, where one set while the binding that reads the list evaluates panics
        for (model, rows) in in_place {
            if model.row_count() == rows.len() {
                sync_rows(&model, &rows, |_| (), crate::bridge::same);
            }
        }
        // outside the borrow: a set can reach into the toolkit
        for (version, count) in woken {
            version.as_ref().set(count);
        }
    }

    /// Reads what the window does now: drops the probes nobody depends on, and counts the reads
    /// and calls that remain while the window counts. Returns whether that changed. Never from
    /// inside a binding: a property is asked about its dependents between evaluations.
    pub(crate) fn settle(&self) -> bool {
        self.settle_while(false)
    }

    /// As [`settle`](Self::settle). A window that `unsettled` still changes what its bindings
    /// read at its next frame (it is shown, and `Surface.visible` isn't true yet) leaves what a
    /// hold counted as it is: a reader in an `if` on `visible` isn't there at the first frame, and
    /// the work it needs would stop and start again.
    pub(crate) fn settle_while(&self, unsettled: bool) -> bool {
        let mut stale = self.stale.replace(false);
        self.probes.borrow_mut().retain(|_, same| {
            let before = same.len();
            same.retain(|probe| probe.version.as_ref().has_dependents());
            stale |= same.len() != before;
            !same.is_empty()
        });
        for (read, had) in self.reads.iter().zip(self.reading.borrow_mut().iter_mut()) {
            let has = read.handle.as_ref().has_dependents();
            stale |= has != *had;
            *had = has;
        }
        if self.handover.get() {
            if unsettled {
                self.stale.set(true);
                return false;
            }
            self.handover.set(false);
        }
        // a window that doesn't count counted nothing since it stopped (`set_counting`)
        if !stale || !self.counts() {
            return false;
        }
        let counted = self.count();
        let changed = *self.counted.borrow() != counted;
        if changed {
            *self.counted.borrow_mut() = counted;
        }
        changed
    }

    /// What the reads and probes count now.
    fn count(&self) -> Counted {
        let mut counted = Counted::default();
        let all = self.holds_all.get() > 0;
        for (read, _) in self
            .reads
            .iter()
            .zip(self.reading.borrow().iter())
            .filter(|(_, has)| all || **has)
        {
            let list = if read.presence {
                &mut counted.presence
            } else {
                &mut counted.reads
            };
            if !list.contains(&read.property) {
                list.push(read.property);
            }
        }
        if !self.counting.get() {
            // a hold counts reads, not asks: an ask answers a binding, and the window counts its
            // own once it shows; a hidden window's stay as it last counted them
            counted.calls.clone_from(&self.counted.borrow().calls);
            return counted;
        }
        let probes = self.probes.borrow();
        let mut calls: Vec<&Probe> = probes
            .values()
            .flatten()
            .filter(|probe| !probe.quiet)
            .collect();
        calls.sort_unstable_by_key(|probe| probe.made);
        counted.calls = calls
            .into_iter()
            .map(|probe| {
                #[cfg(test)]
                tests::ARGUMENT_WORK.with(|work| work.update(|n| n + 1));
                (probe.callback, probe.arguments.clone(), probe.scale)
            })
            .collect();
        counted
    }

    /// Whether the window counts: shown, or a `Logic`. A window that stops counting counts
    /// nothing at once, unless a hold keeps it; one that starts counts what its next settle
    /// finds, after the frame that rebuilt what changed while it was hidden. Returns whether
    /// what it counts changed.
    pub(crate) fn set_counting(&self, counting: bool) -> bool {
        let changed = self.counting.replace(counting) != counting;
        if !counting {
            self.handover.set(false);
        }
        if counting {
            self.stale.update(|stale| stale || changed);
            return false;
        }
        self.empty_unless_held()
    }

    /// Whether the use counts: its window does, or a hold keeps it.
    fn counts(&self) -> bool {
        self.counting.get() || self.holds.get() > 0
    }

    fn empty_unless_held(&self) -> bool {
        if self.counts() {
            return false;
        }
        let emptied = *self.counted.borrow() != Counted::default();
        if emptied {
            *self.counted.borrow_mut() = Counted::default();
        }
        emptied
    }

    /// Keeps the use counting while its window doesn't, until [`release`](Self::release):
    /// [`Held::All`] counts every read now. Returns whether what it counts changed.
    pub(crate) fn hold(&self, held: Held) -> bool {
        self.holds.update(|n| n.saturating_add(1));
        if held == Held::Keep {
            return false;
        }
        self.holds_all.update(|n| n.saturating_add(1));
        let counted = self.count();
        let changed = *self.counted.borrow() != counted;
        if changed {
            *self.counted.borrow_mut() = counted;
        }
        changed
    }

    /// Ends a hold of kind `held`. The last release of a window that doesn't count empties the
    /// use and returns `true`. A window that counts keeps what the hold counted until its next
    /// settle, which a shown window that was drawn since the hold began does after its frame:
    /// a window a handler just showed hasn't evaluated its bindings yet, and counts again by
    /// then without a gap.
    pub(crate) fn release(&self, held: Held) -> bool {
        self.holds.update(|n| n.saturating_sub(1));
        if held == Held::All {
            self.holds_all.update(|n| n.saturating_sub(1));
        }
        if self.holds.get() > 0 {
            return false;
        }
        if self.counting.get() {
            self.stale.set(true);
            self.handover.set(held == Held::All);
            return false;
        }
        self.empty_unless_held()
    }

    /// Whether the window counted a call of the global at its last settle.
    pub(crate) fn counts_calls(&self) -> bool {
        !self.counted.borrow().calls.is_empty()
    }

    /// Whether a hold's count waits for the window's settle.
    pub(crate) fn handing_over(&self) -> bool {
        self.handover.get()
    }

    /// Adds what the window counted at its last settle to `demanded`.
    pub(crate) fn add_to(&self, demanded: &mut Demanded) {
        let counted = self.counted.borrow();
        for &property in &counted.reads {
            demanded.read(property);
        }
        for &property in &counted.presence {
            demanded.read_presence(property);
        }
        for (callback, arguments, scale) in &counted.calls {
            demanded.call(self.global, callback, arguments.clone(), *scale);
        }
    }

    /// What the window counts now: the properties read, plain or `has-…`, and the pure callbacks
    /// called with their arguments, for `msg why`.
    pub(crate) fn counted(&self) -> (Vec<PropertyId>, Vec<(&'static str, Vec<Value>)>) {
        let counted = self.counted.borrow();
        let mut reads = counted.reads.clone();
        reads.extend(
            counted
                .presence
                .iter()
                .filter(|property| !counted.reads.contains(property)),
        );
        let calls = counted
            .calls
            .iter()
            .map(|(callback, arguments, _)| (*callback, arguments.clone()))
            .collect();
        (reads, calls)
    }

    /// What the window counts now, as `Global.member`, for `msg stats` and the tests.
    pub(crate) fn demand(&self, name: &dyn Fn(PropertyId) -> &'static str) -> Vec<String> {
        let counted = self.counted.borrow();
        let mut demand: Vec<String> = counted
            .reads
            .iter()
            .chain(&counted.presence)
            .map(|property| format!("{}.{}", self.global, name(*property)))
            .chain(
                counted
                    .calls
                    .iter()
                    .map(|(callback, ..)| format!("{}.{callback}", self.global)),
            )
            .collect();
        demand.dedup();
        demand
    }
}

/// Whether `probe` is the one of `callback` with `arguments`.
fn is_call(probe: &Probe, callback: &str, arguments: &[Value], scale: f32) -> bool {
    #[cfg(test)]
    tests::ARGUMENT_WORK.with(|work| work.update(|n| n + 1));
    probe.callback == callback
        && probe.scale.to_bits() == scale.to_bits()
        && probe.arguments == arguments
}

#[cfg(test)]
pub(crate) mod tests;
