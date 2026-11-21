//! Attempts: how the latest call of an action on a target went.
//!
//! An attempt is kept per [`AttemptKey`] (an action's name and the values that name its target)
//! in one [`Attempts`] table per service. The table is shared: the UI thread begins an attempt in
//! the click handler, so `busy` shows in the next frame in every window, and the services thread
//! ends it, or refuses it while no run exists.
//!
//! - A call within a busy attempt joins it (the same wanted value), replaces it (another one) or,
//!   for a repeating command, replaces it and is sent again. A call that is replaced has a stale
//!   number: its end changes nothing.
//! - An open attempt (`waiting`, `busy`) stays until it ends.
//! - An ended one stays while a window watches it ([`Attempts::set_watched`]) and for [`GRACE`]
//!   when none does, at most [`UNSEEN_CAP`] of them. It is dropped when a read, or the next change,
//!   finds it older; nothing runs at rest.
//! - The services thread wakes the UI only for a watched key: [`Attempts::take_dirty`] says which.
//! - The wanted value is kept as a keyed hash, never as data, so a passphrase is not held.

use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::Value;

/// How long an ended attempt nobody watches stays: a binding that appears in a `changed` handler
/// after the click asks one frame late.
pub const GRACE: Duration = Duration::from_secs(2);

/// How many ended attempts nobody watches are held at most, the oldest leaving first.
pub const UNSEEN_CAP: usize = 64;

/// One value that names a target: a string, a flag, a number or an enum's variant, held as plain
/// data so the table crosses threads. A float's bits stand for it, so a key never holds a NaN
/// that differs from itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetValue {
    /// A `bool`.
    Bool(bool),
    /// A number, by its bits (`-0.0` is `0.0`).
    Number(u64),
    /// A string, or an enum's variant name.
    Text(Box<str>),
    /// A value no target is made of: a list, a struct or an image.
    Other,
}

impl TargetValue {
    /// What `value` stands for as a target.
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Number(number) => Self::number(*number),
            Value::String(text) => Self::Text(text.as_str().into()),
            Value::Enum { variant, .. } => Self::Text(variant.as_ref().into()),
            _ => Self::Other,
        }
    }

    /// A number as a target.
    pub fn number(number: f64) -> Self {
        Self::Number(if number == 0.0 { 0 } else { number.to_bits() })
    }
}

/// What an attempt is of: an action's or a query's callback, with the values that name its target.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AttemptKey {
    global: &'static str,
    /// The action's name, kebab case: `set-active`.
    callback: &'static str,
    /// An action's declared target values, in field order.
    target: Box<[TargetValue]>,
}

impl AttemptKey {
    /// The key of `callback` of `global` on `target`.
    pub fn new(
        global: &'static str,
        callback: &'static str,
        target: impl IntoIterator<Item = TargetValue>,
    ) -> Self {
        Self {
            global,
            callback,
            target: target.into_iter().collect(),
        }
    }

    /// The key of `callback` of `global` on the `target` positions of a call's `values`.
    pub fn of(
        global: &'static str,
        callback: &'static str,
        values: &[Value],
        target: &[usize],
    ) -> Self {
        Self::new(
            global,
            callback,
            target
                .iter()
                .filter_map(|at| values.get(*at))
                .map(TargetValue::of),
        )
    }

    /// The global's name.
    pub const fn global(&self) -> &'static str {
        self.global
    }

    /// The action's name.
    pub const fn callback(&self) -> &'static str {
        self.callback
    }

    /// The values that name the target.
    pub fn target(&self) -> &[TargetValue] {
        &self.target
    }
}

/// Where an attempt is, as a config reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AttemptStatus {
    /// Nothing to show: never tried, or it ended and nobody watched it.
    #[default]
    Idle,
    /// Called while the service is unavailable; it becomes `busy` when the service is back, or
    /// fails (`unavailable`) after the service's wait.
    Waiting,
    /// Sent and not ended; for a query, not answered yet.
    Busy,
    /// It worked.
    Done,
    /// It didn't: the failure says why.
    Failed,
}

/// The reasons every service's failure enum starts with, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shared {
    /// It didn't work, for a reason no other value names.
    Failed,
    /// The service or its daemon isn't there.
    Unavailable,
    /// What the call names doesn't exist.
    NotFound,
    /// The daemon refused it: no permission.
    NotAllowed,
    /// It took too long.
    TimedOut,
    /// The call's arguments are no good.
    Invalid,
}

impl Shared {
    /// The six, in the order a failure enum declares them.
    pub const ALL: [Self; 6] = [
        Self::Failed,
        Self::Unavailable,
        Self::NotFound,
        Self::NotAllowed,
        Self::TimedOut,
        Self::Invalid,
    ];

    /// The variant's name as a config reads it.
    pub const fn variant(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Unavailable => "unavailable",
            Self::NotFound => "not-found",
            Self::NotAllowed => "not-allowed",
            Self::TimedOut => "timed-out",
            Self::Invalid => "invalid",
        }
    }
}

/// What a failure carries, erased: the variant of the global's reason enum and a line for a
/// person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    /// The variant's name as declared.
    pub reason: Cow<'static, str>,
    /// Why, for a person.
    pub detail: String,
}

impl Failed {
    /// A failure with one of the shared reasons.
    pub fn shared(shared: Shared, detail: impl Into<String>) -> Self {
        Self {
            reason: Cow::Borrowed(shared.variant()),
            detail: detail.into(),
        }
    }
}

/// An attempt as it reads: its status, and the failure while it has failed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttemptValue {
    /// Where it is.
    pub status: AttemptStatus,
    /// Why, when `status` is `Failed`.
    pub failed: Option<Failed>,
}

impl AttemptValue {
    const fn of(status: AttemptStatus) -> Self {
        Self {
            status,
            failed: None,
        }
    }

    /// Nothing to show.
    pub const IDLE: Self = Self::of(AttemptStatus::Idle);
    /// Called while the service is unavailable.
    pub const WAITING: Self = Self::of(AttemptStatus::Waiting);
    /// Sent and not ended.
    pub const BUSY: Self = Self::of(AttemptStatus::Busy);
    /// It worked.
    pub const DONE: Self = Self::of(AttemptStatus::Done);

    /// Why it failed, as the global's reason says: `None` while it hasn't failed, or when the
    /// reason isn't a variant of `R`.
    pub fn failure<R: super::FailureReason>(&self) -> Option<super::Failure<R>> {
        super::Failure::from_failed(self.failed.as_ref()?)
    }

    /// It didn't, for `failed`.
    pub const fn failed(failed: Failed) -> Self {
        Self {
            status: AttemptStatus::Failed,
            failed: Some(failed),
        }
    }
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// It worked.
    Done,
    /// It didn't.
    Failed(Failed),
}

impl Ended {
    fn value(self) -> AttemptValue {
        match self {
            Self::Done => AttemptValue::DONE,
            Self::Failed(failed) => AttemptValue::failed(failed),
        }
    }
}

/// One call of an attempt: which it is of, and when. A call that is not the attempt's latest is
/// stale, and what it ends changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    key: Arc<AttemptKey>,
    number: u64,
    epoch: u64,
}

impl Call {
    /// The attempt's key.
    pub fn key(&self) -> &AttemptKey {
        &self.key
    }

    /// The service start it was made in.
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }
}

/// What [`Attempts::begin`] made of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Began {
    /// A new attempt: send the action.
    Started(Call),
    /// It replaced a busy one: send the action.
    Replaced(Call),
    /// It asked for what the busy one already does: send nothing.
    Joined,
}

#[derive(Debug)]
enum Phase {
    Waiting {
        since: Instant,
    },
    Busy,
    Ended {
        value: AttemptValue,
        at: Instant,
        /// Whether a window watched it since it ended: it stays while watched, and goes when not.
        seen: bool,
    },
}

#[derive(Debug)]
struct Entry {
    call: u64,
    /// A keyed hash of the wanted value: the data itself is never held.
    wanted: u64,
    epoch: u64,
    phase: Phase,
}

impl Entry {
    const fn open(&self) -> bool {
        matches!(self.phase, Phase::Waiting { .. } | Phase::Busy)
    }
}

/// The table's data, without a lock or a clock: every change takes the time it happens at.
#[derive(Debug)]
struct Table {
    entries: HashMap<Arc<AttemptKey>, Entry>,
    watched: HashSet<Arc<AttemptKey>>,
    /// The ended entries nobody watched, oldest first.
    unseen: VecDeque<(Arc<AttemptKey>, Instant)>,
    /// Watched keys whose value changed on the services thread since the UI last drained.
    dirty: HashSet<Arc<AttemptKey>>,
    notified: bool,
    next_call: u64,
    epoch: u64,
    wait: Duration,
}

impl Table {
    fn new(wait: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            watched: HashSet::new(),
            unseen: VecDeque::new(),
            dirty: HashSet::new(),
            notified: false,
            next_call: 0,
            epoch: 0,
            wait,
        }
    }

    fn call_number(&mut self) -> u64 {
        self.next_call += 1;
        self.next_call
    }

    fn mark(&mut self, key: &Arc<AttemptKey>) {
        if self.watched.contains(key) {
            self.dirty.insert(Arc::clone(key));
        }
    }

    /// Whether the UI has to be told: once per drain.
    fn wake_due(&mut self) -> bool {
        if self.dirty.is_empty() || self.notified {
            return false;
        }
        self.notified = true;
        true
    }

    fn take_dirty(&mut self) -> Vec<AttemptKey> {
        self.notified = false;
        self.dirty.drain().map(|key| (*key).clone()).collect()
    }

    fn visible(entry: &Entry, now: Instant) -> bool {
        match &entry.phase {
            Phase::Ended { at, seen, .. } => *seen || *at + GRACE > now,
            _ => true,
        }
    }

    /// Drops the unwatched ended entries older than the grace, the oldest first.
    fn expire(&mut self, now: Instant) {
        while let Some((key, at)) = self.unseen.front() {
            if *at + GRACE > now {
                break;
            }
            let key = Arc::clone(key);
            self.unseen.pop_front();
            self.entries.remove(&key);
        }
    }

    fn unlist(&mut self, key: &AttemptKey) {
        self.unseen.retain(|(unseen, _)| **unseen != *key);
    }

    fn open_phase(available: bool, now: Instant) -> Phase {
        if available {
            Phase::Busy
        } else {
            Phase::Waiting { since: now }
        }
    }

    fn begin(
        &mut self,
        key: &AttemptKey,
        wanted: u64,
        repeat: bool,
        available: bool,
        now: Instant,
    ) -> Began {
        self.expire(now);
        let replaces = match self.entries.get(key) {
            Some(entry) if entry.open() => {
                if !repeat && entry.wanted == wanted {
                    return Began::Joined;
                }
                true
            }
            _ => false,
        };
        let number = self.call_number();
        let phase = Self::open_phase(available, now);
        let epoch = self.epoch;
        let key = self.replace(key, number, wanted, epoch, phase);
        let call = Call { key, number, epoch };
        if replaces {
            Began::Replaced(call)
        } else {
            Began::Started(call)
        }
    }

    fn replace(
        &mut self,
        key: &AttemptKey,
        call: u64,
        wanted: u64,
        epoch: u64,
        phase: Phase,
    ) -> Arc<AttemptKey> {
        self.unlist(key);
        let entry = Entry {
            call,
            wanted,
            epoch,
            phase,
        };
        if let Some(slot) = self.entries.get_mut(key) {
            *slot = entry;
        } else {
            self.entries.insert(Arc::new(key.clone()), entry);
        }
        self.entries
            .get_key_value(key)
            .map_or_else(|| Arc::new(key.clone()), |(key, _)| Arc::clone(key))
    }

    fn read(&mut self, key: &AttemptKey, now: Instant) -> AttemptValue {
        let Some(entry) = self.entries.get(key) else {
            return AttemptValue::IDLE;
        };
        if !Self::visible(entry, now) {
            self.unlist(key);
            self.entries.remove(key);
            return AttemptValue::IDLE;
        }
        match &entry.phase {
            Phase::Waiting { .. } => AttemptValue::WAITING,
            Phase::Busy => AttemptValue::BUSY,
            Phase::Ended { value, .. } => value.clone(),
        }
    }

    fn current(&mut self, call: &Call) -> Option<&mut Entry> {
        self.entries
            .get_mut(&*call.key)
            .filter(|entry| entry.call == call.number)
    }

    fn taken(&mut self, call: &Call) {
        if let Some(entry) = self.current(call)
            && matches!(entry.phase, Phase::Waiting { .. })
        {
            entry.phase = Phase::Busy;
            self.mark(&call.key);
        }
    }

    /// Ends the entry of `key` while it is open; the first end wins.
    fn end(&mut self, key: &Arc<AttemptKey>, value: AttemptValue, now: Instant) {
        let seen = self.watched.contains(key);
        let Some(entry) = self.entries.get_mut(&**key) else {
            return;
        };
        if !entry.open() {
            return;
        }
        entry.phase = Phase::Ended {
            value,
            at: now,
            seen,
        };
        if seen {
            self.dirty.insert(Arc::clone(key));
            return;
        }
        self.expire(now);
        self.unseen.push_back((Arc::clone(key), now));
        if self.unseen.len() > UNSEEN_CAP
            && let Some((oldest, _)) = self.unseen.pop_front()
        {
            self.entries.remove(&oldest);
        }
    }

    fn resolve(&mut self, call: &Call, ended: Ended, now: Instant) {
        if self.current(call).is_some() {
            self.end(&Arc::clone(&call.key), ended.value(), now);
        }
    }

    fn begin_own(
        &mut self,
        key: &AttemptKey,
        wanted: u64,
        epoch: u64,
        now: Instant,
    ) -> Option<Call> {
        self.expire(now);
        let state = self
            .entries
            .get(key)
            .map(|entry| (entry.open(), entry.wanted, entry.call));
        match state {
            Some((true, same, number)) if same == wanted => {
                let entry = self.entries.get_key_value(key)?;
                Some(Call {
                    key: Arc::clone(entry.0),
                    number,
                    epoch: entry.1.epoch,
                })
            }
            Some((true, ..)) => {
                let number = self.call_number();
                let key = self.replace(key, number, wanted, epoch, Phase::Busy);
                Some(Call { key, number, epoch })
            }
            _ if self.watched.contains(key) => {
                let number = self.call_number();
                let key = self.replace(key, number, wanted, epoch, Phase::Busy);
                Some(Call { key, number, epoch })
            }
            _ => None,
        }
    }

    /// Fails every open entry of `epoch` that `which` accepts.
    fn fail_epoch(
        &mut self,
        epoch: u64,
        which: impl Fn(&Phase) -> bool,
        failed: &Failed,
        now: Instant,
    ) {
        let keys: Vec<Arc<AttemptKey>> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.epoch == epoch && which(&entry.phase))
            .map(|(key, _)| Arc::clone(key))
            .collect();
        for key in keys {
            self.end(&key, AttemptValue::failed(failed.clone()), now);
        }
    }

    fn expire_waiting(&mut self, now: Instant) -> Vec<AttemptKey> {
        let wait = self.wait;
        let late: Vec<Arc<AttemptKey>> = self
            .entries
            .iter()
            .filter(
                |(_, entry)| matches!(entry.phase, Phase::Waiting { since } if since + wait <= now),
            )
            .map(|(key, _)| Arc::clone(key))
            .collect();
        let failed = Failed::shared(Shared::Unavailable, "the service did not come back in time");
        for key in &late {
            self.end(key, AttemptValue::failed(failed.clone()), now);
        }
        late.iter().map(|key| (**key).clone()).collect()
    }

    fn next_waiting(&self) -> Option<Instant> {
        self.entries
            .values()
            .filter_map(|entry| match entry.phase {
                Phase::Waiting { since } => Some(since + self.wait),
                _ => None,
            })
            .min()
    }

    fn set_watched(&mut self, keys: &[AttemptKey], now: Instant) -> Vec<AttemptKey> {
        self.expire(now);
        self.watched.clear();
        self.watched.extend(keys.iter().map(|key| {
            self.entries
                .get_key_value(key)
                .map_or_else(|| Arc::new(key.clone()), |(known, _)| Arc::clone(known))
        }));
        let mut gone = Vec::new();
        // what ended while no window watched it: a binding that kept its value meanwhile (a
        // window hidden and shown again) reads the end now
        let mut woken = Vec::new();
        for (key, entry) in &mut self.entries {
            if let Phase::Ended { seen, .. } = &mut entry.phase {
                if self.watched.contains(key) {
                    if !*seen {
                        woken.push((**key).clone());
                    }
                    *seen = true;
                } else if *seen {
                    gone.push(Arc::clone(key));
                }
            }
        }
        for key in &gone {
            self.entries.remove(key);
        }
        let watched = &self.watched;
        self.dirty.retain(|key| watched.contains(key));
        let entries = &self.entries;
        self.unseen.retain(|(key, _)| {
            entries
                .get(key)
                .is_some_and(|entry| matches!(entry.phase, Phase::Ended { seen: false, .. }))
        });
        // an entry that became seen is no longer listed; an unwatched one that was never seen is
        // already listed
        gone.iter()
            .map(|key| (**key).clone())
            .chain(woken)
            .collect()
    }
}

/// One service's attempts, shared by the UI thread, the service's queue and its runs. See the
/// module's docs.
pub struct Attempts {
    table: Mutex<Table>,
    /// Told, off the table's lock, that a watched key changed: once until the UI drains.
    notify: Arc<dyn Fn() + Send + Sync>,
    hasher: RandomState,
}

impl fmt::Debug for Attempts {
    /// The table as it is: a wanted value shows as its hash.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Attempts")
            .field("entries", &table.entries)
            .field("watched", &table.watched)
            .finish_non_exhaustive()
    }
}

impl Attempts {
    /// An empty table. `wait` is how long a call waits for an unavailable service; `notify` is
    /// called, from the services thread, after a watched attempt changed.
    pub fn new(wait: Duration, notify: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            table: Mutex::new(Table::new(wait)),
            notify,
            hasher: RandomState::new(),
        })
    }

    fn change<T>(&self, change: impl FnOnce(&mut Table, Instant) -> T) -> T {
        let (out, wake) = {
            let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            let out = change(&mut table, Instant::now());
            (out, table.wake_due())
        };
        if wake {
            (self.notify)();
        }
        out
    }

    /// A keyed hash of the values of `values` that `target` doesn't name: what a call wants.
    pub fn wanted(&self, values: &[Value], target: &[usize]) -> u64 {
        let mut hasher = self.hasher.build_hasher();
        for (at, value) in values.iter().enumerate() {
            if !target.contains(&at) {
                value.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// The service start that begins now: calls begun from here on belong to it.
    pub fn next_epoch(&self) -> u64 {
        self.change(|table, _| {
            table.epoch += 1;
            table.epoch
        })
    }

    /// UI thread: a window called the action. `repeat` sends a call that a busy one would join;
    /// `available` is whether the service is running now, or the call waits.
    pub fn begin(&self, key: &AttemptKey, wanted: u64, repeat: bool, available: bool) -> Began {
        self.change(|table, now| table.begin(key, wanted, repeat, available, now))
    }

    /// What the attempt is now: idle for none, or one that ended unwatched past the grace.
    pub fn read(&self, key: &AttemptKey) -> AttemptValue {
        self.change(|table, now| table.read(key, now))
    }

    /// UI thread: the attempts the windows watch now. An ended one nobody watches any more goes;
    /// the keys that went, and those that ended while nobody watched and are watched now, are
    /// returned, for the bindings that read them.
    pub fn set_watched(&self, keys: &[AttemptKey]) -> Vec<AttemptKey> {
        self.change(|table, now| table.set_watched(keys, now))
    }

    /// UI thread: the watched keys that changed on the services thread.
    pub fn take_dirty(&self) -> Vec<AttemptKey> {
        self.change(|table, _| table.take_dirty())
    }

    /// UI thread: fails the calls that waited longer than the wait; the keys that failed.
    pub fn expire_waiting(&self) -> Vec<AttemptKey> {
        self.change(Table::expire_waiting)
    }

    /// When the first waiting call reaches its bound; `None` while none waits.
    pub fn next_waiting(&self) -> Option<Instant> {
        self.table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_waiting()
    }

    /// The call went from the queue to a handler: `waiting` becomes `busy`.
    pub fn taken(&self, call: &Call) {
        self.change(|table, _| table.taken(call));
    }

    /// The call ended. The first end of the latest call wins; a stale call changes nothing.
    pub fn resolve(&self, call: &Call, ended: Ended) {
        self.change(|table, now| table.resolve(call, ended, now));
    }

    /// The call was refused: it fails with `shared`.
    pub fn refuse(&self, call: &Call, shared: Shared, detail: &str) {
        self.resolve(call, Ended::Failed(Failed::shared(shared, detail)));
    }

    /// A service's own try (NetworkManager activating on its own) of `key`, with the wanted
    /// value `wanted`. It is recorded only while the key is watched or in flight; `None` otherwise.
    pub fn begin_own(&self, key: &AttemptKey, wanted: u64, epoch: u64) -> Option<Call> {
        self.change(|table, now| table.begin_own(key, wanted, epoch, now))
    }

    /// A run ended: every `busy` attempt of `epoch` fails. A waiting one is left to its bound.
    pub fn fail_taken(&self, epoch: u64, shared: Shared, detail: &str) {
        let failed = Failed::shared(shared, detail);
        self.change(|table, now| {
            table.fail_epoch(epoch, |phase| matches!(phase, Phase::Busy), &failed, now);
        });
    }

    /// The queue closed: every waiting and busy attempt of `epoch` fails.
    pub fn fail_open(&self, epoch: u64, shared: Shared, detail: &str) {
        let failed = Failed::shared(shared, detail);
        self.change(|table, now| table.fail_epoch(epoch, |_| true, &failed, now));
    }

    /// Whether `call` is still its attempt's latest and open.
    pub fn is_current(&self, call: &Call) -> bool {
        self.change(|table, _| table.current(call).is_some_and(|entry| entry.open()))
    }

    /// How many attempts the table holds, the expired ones not counted: for a test of what stays.
    pub fn len(&self) -> usize {
        self.change(|table, now| {
            table.expire(now);
            table.entries.len()
        })
    }

    /// Whether the table holds nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use proptest::prelude::*;

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    fn key(n: u8) -> AttemptKey {
        AttemptKey::new("Test", "set", [TargetValue::number(f64::from(n))])
    }

    fn table() -> (Arc<Attempts>, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&wakes);
        let attempts = Attempts::new(
            WAIT,
            Arc::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
            }),
        );
        attempts.next_epoch();
        (attempts, wakes)
    }

    fn started(began: Began) -> Call {
        match began {
            Began::Started(call) | Began::Replaced(call) => call,
            Began::Joined => panic!("joined"),
        }
    }

    fn status(attempts: &Attempts, n: u8) -> AttemptStatus {
        attempts.read(&key(n)).status
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_of_a_thousand_unwatched_calls_leaves_nothing_after_the_grace() {
        let (attempts, wakes) = table();
        for n in 0..1_000_u32 {
            let key = AttemptKey::new("Test", "set", [TargetValue::number(f64::from(n))]);
            let call = started(attempts.begin(&key, 1, false, true));
            attempts.taken(&call);
            attempts.resolve(&call, Ended::Done);
        }
        assert!(attempts.len() <= UNSEEN_CAP, "held {}", attempts.len());
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            0,
            "nobody watched: nobody woke"
        );
        assert_eq!(attempts.take_dirty(), Vec::<AttemptKey>::new());
        tokio::time::advance(GRACE).await;
        assert!(attempts.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_ended_attempt_stays_while_watched_and_goes_when_unwatched() {
        let (attempts, wakes) = table();
        let call = started(attempts.begin(&key(1), 1, false, true));
        assert_eq!(status(&attempts, 1), AttemptStatus::Busy);
        attempts.set_watched(&[key(1)]);
        attempts.resolve(&call, Ended::Done);
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "a watched end wakes once");
        assert_eq!(attempts.take_dirty(), [key(1)]);
        tokio::time::advance(GRACE * 5).await;
        assert_eq!(
            status(&attempts, 1),
            AttemptStatus::Done,
            "it stays while watched"
        );
        assert_eq!(attempts.set_watched(&[]), [key(1)]);
        assert_eq!(status(&attempts, 1), AttemptStatus::Idle, "and goes after");
        attempts.set_watched(&[key(1)]);
        assert_eq!(
            status(&attempts, 1),
            AttemptStatus::Idle,
            "watched again, it is not back"
        );
        assert!(attempts.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_attempt_that_ended_unwatched_is_returned_when_it_is_watched_again() {
        let (attempts, _) = table();
        let call = started(attempts.begin(&key(1), 1, false, true));
        attempts.set_watched(&[key(1)]);
        // a window hidden: it watches nothing, and keeps the value its binding had
        attempts.set_watched(&[]);
        attempts.resolve(&call, Ended::Done);
        assert_eq!(
            attempts.set_watched(&[key(1)]),
            [key(1)],
            "its binding reads the end"
        );
        assert_eq!(attempts.set_watched(&[key(1)]), Vec::<AttemptKey>::new());
        assert_eq!(status(&attempts, 1), AttemptStatus::Done);
    }

    #[tokio::test(start_paused = true)]
    async fn an_ended_attempt_nobody_watched_yet_is_there_for_the_grace() {
        let (attempts, _) = table();
        let call = started(attempts.begin(&key(1), 1, false, true));
        attempts.resolve(&call, Ended::Done);
        tokio::time::advance(GRACE.saturating_sub(Duration::from_millis(1))).await;
        assert_eq!(
            status(&attempts, 1),
            AttemptStatus::Done,
            "a binding asks a frame later"
        );
        attempts.set_watched(&[key(1)]);
        tokio::time::advance(GRACE * 3).await;
        assert_eq!(status(&attempts, 1), AttemptStatus::Done);
        attempts.set_watched(&[]);
        assert_eq!(status(&attempts, 1), AttemptStatus::Idle);
    }

    #[tokio::test(start_paused = true)]
    async fn the_same_wanted_value_while_busy_joins() {
        let (attempts, _) = table();
        let first = started(attempts.begin(&key(1), 7, false, true));
        assert_eq!(attempts.begin(&key(1), 7, false, true), Began::Joined);
        assert_eq!(
            attempts.begin(&key(2), 7, false, true),
            Began::Started(Call {
                key: Arc::new(key(2)),
                number: 2,
                epoch: 1,
            })
        );
        attempts.resolve(&first, Ended::Done);
        assert_eq!(status(&attempts, 1), AttemptStatus::Done);
        assert!(matches!(
            attempts.begin(&key(1), 7, false, true),
            Began::Started(_)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn another_wanted_value_replaces_and_the_old_end_is_ignored() {
        let (attempts, _) = table();
        attempts.set_watched(&[key(1)]);
        let old = started(attempts.begin(&key(1), 1, false, true));
        let Began::Replaced(new) = attempts.begin(&key(1), 2, false, true) else {
            panic!("not replaced");
        };
        attempts.resolve(&old, Ended::Failed(Failed::shared(Shared::Failed, "old")));
        attempts.taken(&old);
        assert_eq!(
            status(&attempts, 1),
            AttemptStatus::Busy,
            "the old end never shows"
        );
        assert!(!attempts.is_current(&old));
        assert!(attempts.is_current(&new));
        attempts.resolve(&new, Ended::Done);
        attempts.resolve(&new, Ended::Failed(Failed::shared(Shared::Failed, "later")));
        assert_eq!(
            attempts.read(&key(1)),
            AttemptValue::DONE,
            "the first end wins"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_repeat_command_is_sent_each_time() {
        let (attempts, _) = table();
        let first = started(attempts.begin(&key(1), 1, true, true));
        let Began::Replaced(second) = attempts.begin(&key(1), 1, true, true) else {
            panic!("a repeat is sent again");
        };
        attempts.resolve(&first, Ended::Done);
        assert_eq!(
            status(&attempts, 1),
            AttemptStatus::Busy,
            "the earlier call's end is stale"
        );
        attempts.resolve(&second, Ended::Done);
        assert_eq!(status(&attempts, 1), AttemptStatus::Done);
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_ends_fails_busy_and_not_waiting() {
        let (attempts, _) = table();
        let busy = started(attempts.begin(&key(1), 1, false, true));
        let waiting = started(attempts.begin(&key(2), 1, false, false));
        assert_eq!(status(&attempts, 2), AttemptStatus::Waiting);
        attempts.fail_taken(busy.epoch(), Shared::Unavailable, "restarted");
        assert_eq!(
            attempts.read(&key(1)).failed,
            Some(Failed::shared(Shared::Unavailable, "restarted"))
        );
        assert_eq!(status(&attempts, 2), AttemptStatus::Waiting, "still queued");
        attempts.taken(&waiting);
        assert_eq!(status(&attempts, 2), AttemptStatus::Busy);
        attempts.fail_open(waiting.epoch(), Shared::Unavailable, "stopped");
        assert_eq!(status(&attempts, 2), AttemptStatus::Failed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_is_read_before_anybody_watched() {
        let (attempts, _) = table();
        let call = started(attempts.begin(&key(5), 1, false, true));
        attempts.refuse(&call, Shared::NotAllowed, "no");
        tokio::time::advance(Duration::from_millis(500)).await;
        attempts.set_watched(&[key(5)]);
        assert_eq!(
            attempts.read(&key(5)),
            AttemptValue::failed(Failed::shared(Shared::NotAllowed, "no"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_epoch_cannot_fail_the_new_one() {
        let (attempts, _) = table();
        let old = started(attempts.begin(&key(1), 1, false, true));
        let epoch = attempts.next_epoch();
        let new = started(attempts.begin(&key(2), 1, false, true));
        assert_eq!((old.epoch(), new.epoch()), (epoch - 1, epoch));
        attempts.fail_open(old.epoch(), Shared::Unavailable, "the old one stopped");
        assert_eq!(status(&attempts, 1), AttemptStatus::Failed);
        assert_eq!(status(&attempts, 2), AttemptStatus::Busy);
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_call_fails_at_the_bound_and_its_late_pick_up_is_ignored() {
        let (attempts, _) = table();
        let call = started(attempts.begin(&key(1), 1, false, false));
        assert_eq!(attempts.next_waiting(), Some(Instant::now() + WAIT));
        tokio::time::advance(WAIT.saturating_sub(Duration::from_millis(1))).await;
        assert_eq!(attempts.expire_waiting(), Vec::<AttemptKey>::new());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(attempts.expire_waiting(), [key(1)]);
        assert_eq!(attempts.next_waiting(), None);
        attempts.taken(&call);
        attempts.resolve(&call, Ended::Done);
        assert_eq!(
            status(&attempts, 1),
            AttemptStatus::Failed,
            "the late end is ignored"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_becomes_busy_for_a_watched_key_and_wakes() {
        let (attempts, wakes) = table();
        attempts.set_watched(&[key(1)]);
        let call = started(attempts.begin(&key(1), 1, false, false));
        attempts.taken(&call);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(attempts.take_dirty(), [key(1)]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_own_try_is_recorded_only_while_watched_or_in_flight() {
        let (attempts, _) = table();
        assert_eq!(attempts.begin_own(&key(1), 1, 1), None);
        assert!(attempts.is_empty());
        attempts.set_watched(&[key(1)]);
        let own = attempts.begin_own(&key(1), 1, 1).expect("watched");
        assert_eq!(status(&attempts, 1), AttemptStatus::Busy);
        assert_eq!(
            attempts.begin_own(&key(1), 1, 1),
            Some(own.clone()),
            "the same wanted joins"
        );
        assert_eq!(attempts.begin(&key(1), 1, false, true), Began::Joined);
        attempts.resolve(&own, Ended::Done);
        attempts.set_watched(&[]);
        let call = started(attempts.begin(&key(2), 1, false, true));
        let again = attempts.begin_own(&key(2), 2, 1).expect("in flight");
        assert!(
            !attempts.is_current(&call),
            "another wanted value replaces it"
        );
        assert!(attempts.is_current(&again));
    }

    #[test]
    fn the_table_holds_no_wanted_data() {
        let (attempts, _) = table();
        let secret = "correct horse battery";
        let values = [Value::String("wlan0".into()), Value::String(secret.into())];
        let wanted = attempts.wanted(&values, &[0]);
        attempts.begin(&key(1), wanted, false, true);
        let shown = format!("{attempts:?}");
        assert!(!shown.contains(secret), "{shown}");
        assert!(shown.contains(&wanted.to_string()));
        assert_ne!(
            wanted,
            attempts.wanted(&values, &[1]),
            "the target is not wanted"
        );
    }

    #[tokio::test]
    async fn reading_two_hundred_attempts_and_clicking_one_costs_microseconds() {
        use std::time::Instant as Clock;
        let (attempts, _) = table();
        let keys: Vec<AttemptKey> = (0..200_u8).map(key).collect();
        attempts.set_watched(&keys);
        let started = Clock::now();
        let rounds = 1_000_u32;
        for _ in 0..rounds {
            for key in &keys {
                std::hint::black_box(attempts.read(key));
            }
        }
        let per_read = started.elapsed() / (rounds * 200);
        let started = Clock::now();
        for round in 0..rounds {
            let wanted = u64::from(round);
            attempts.begin(&keys[0], wanted, false, true);
        }
        let per_click = started.elapsed() / rounds;
        eprintln!("a read of 200 watched attempts: {per_read:?}; a click: {per_click:?}");
        assert!(per_read < Duration::from_micros(20), "{per_read:?}");
        assert!(per_click < Duration::from_micros(50), "{per_click:?}");
    }

    #[derive(Debug, Clone)]
    enum Step {
        Begin {
            key: u8,
            wanted: u8,
            repeat: bool,
            available: bool,
        },
        Taken(u8),
        Resolve {
            key: u8,
            stale: bool,
            ok: bool,
        },
        Refuse(u8),
        BeginOwn {
            key: u8,
            wanted: u8,
        },
        SetWatched(Vec<u8>),
        NextEpoch,
        FailTaken(bool),
        FailOpen(bool),
        ExpireWaiting,
        Advance(u16),
        Read(u8),
    }

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        let key = 0..4_u8;
        let wanted = 0..3_u8;
        prop::collection::vec(
            prop_oneof![
                (key.clone(), wanted.clone(), any::<bool>(), any::<bool>()).prop_map(
                    |(key, wanted, repeat, available)| Step::Begin {
                        key,
                        wanted,
                        repeat,
                        available
                    }
                ),
                key.clone().prop_map(Step::Taken),
                (key.clone(), any::<bool>(), any::<bool>())
                    .prop_map(|(key, stale, ok)| Step::Resolve { key, stale, ok }),
                key.clone().prop_map(Step::Refuse),
                (key.clone(), wanted).prop_map(|(key, wanted)| Step::BeginOwn { key, wanted }),
                prop::collection::vec(key.clone(), 0..5).prop_map(Step::SetWatched),
                Just(Step::NextEpoch),
                any::<bool>().prop_map(Step::FailTaken),
                any::<bool>().prop_map(Step::FailOpen),
                Just(Step::ExpireWaiting),
                (0..6_000_u16).prop_map(Step::Advance),
                key.prop_map(Step::Read),
            ],
            0..160,
        )
    }

    /// The straight-line reference: what each key reads, with no laziness.
    #[derive(Debug, Clone)]
    struct Model {
        call: u64,
        wanted: u64,
        epoch: u64,
        phase: ModelPhase,
    }

    #[derive(Debug, Clone, PartialEq)]
    enum ModelPhase {
        Waiting(Instant),
        Busy,
        Ended {
            value: AttemptValue,
            at: Instant,
            seen: bool,
        },
    }

    impl Model {
        fn open(&self) -> bool {
            !matches!(self.phase, ModelPhase::Ended { .. })
        }
    }

    struct World {
        table: Table,
        model: HashMap<u8, Model>,
        watched: HashSet<u8>,
        calls: HashMap<u8, Vec<Call>>,
        now: Instant,
        /// Every call number handed out, to check none repeats.
        numbers: HashSet<u64>,
        wakes_since_drain: usize,
    }

    impl World {
        fn new(start: Instant) -> Self {
            let mut table = Table::new(WAIT);
            table.epoch = 1;
            Self {
                table,
                model: HashMap::new(),
                watched: HashSet::new(),
                calls: HashMap::new(),
                now: start,
                numbers: HashSet::new(),
                wakes_since_drain: 0,
            }
        }

        fn model_visible(&self, n: u8) -> Option<&Model> {
            self.model.get(&n).filter(|model| match &model.phase {
                ModelPhase::Ended { at, seen, .. } => *seen || *at + GRACE > self.now,
                _ => true,
            })
        }

        fn model_end(&mut self, n: u8, value: AttemptValue) {
            let seen = self.watched.contains(&n);
            let now = self.now;
            if let Some(model) = self.model.get_mut(&n).filter(|model| model.open()) {
                model.phase = ModelPhase::Ended {
                    value,
                    at: now,
                    seen,
                };
            }
        }

        fn note_call(&mut self, n: u8, call: &Call) {
            assert!(
                self.numbers.insert(call.number)
                    || self.calls.get(&n).is_some_and(|c| c.contains(call)),
                "call number {} repeated",
                call.number
            );
            let calls = self.calls.entry(n).or_default();
            if !calls.contains(call) {
                calls.push(call.clone());
            }
        }

        fn wake(&mut self) {
            if self.table.wake_due() {
                self.wakes_since_drain += 1;
            }
        }

        fn model_phase(&self, available: bool) -> ModelPhase {
            if available {
                ModelPhase::Busy
            } else {
                ModelPhase::Waiting(self.now)
            }
        }

        #[expect(clippy::too_many_lines, reason = "one arm per step of the model")]
        fn step(&mut self, step: &Step) {
            let now = self.now;
            match *step {
                Step::Begin {
                    key: n,
                    wanted,
                    repeat,
                    available,
                } => {
                    let wanted = u64::from(wanted);
                    let began = self.table.begin(&key(n), wanted, repeat, available, now);
                    let open = self.model_visible(n).is_some_and(Model::open);
                    let same = self
                        .model_visible(n)
                        .is_some_and(|model| model.wanted == wanted);
                    let joins = open && !repeat && same;
                    assert_eq!(matches!(began, Began::Joined), joins);
                    if let Began::Started(call) | Began::Replaced(call) = &began {
                        assert_eq!(matches!(began, Began::Replaced(_)), open);
                        self.note_call(n, call);
                        let phase = self.model_phase(available);
                        self.model.insert(
                            n,
                            Model {
                                call: call.number,
                                wanted,
                                epoch: call.epoch,
                                phase,
                            },
                        );
                    }
                }
                Step::Taken(n) => {
                    if let Some(call) = self.calls.get(&n).and_then(|c| c.last()).cloned() {
                        self.table.taken(&call);
                        if let Some(model) = self.model.get_mut(&n)
                            && model.call == call.number
                            && matches!(model.phase, ModelPhase::Waiting(_))
                        {
                            model.phase = ModelPhase::Busy;
                        }
                    }
                }
                Step::Resolve { key: n, stale, ok } => {
                    let calls = self.calls.get(&n).cloned().unwrap_or_default();
                    let call = if stale { calls.first() } else { calls.last() };
                    if let Some(call) = call.cloned() {
                        let ended = if ok {
                            Ended::Done
                        } else {
                            Ended::Failed(Failed::shared(Shared::Failed, "x"))
                        };
                        let value = ended.clone().value();
                        self.table.resolve(&call, ended, now);
                        if self
                            .model
                            .get(&n)
                            .is_some_and(|model| model.call == call.number)
                        {
                            self.model_end(n, value);
                        }
                    }
                }
                Step::Refuse(n) => {
                    if let Some(call) = self.calls.get(&n).and_then(|c| c.last()).cloned() {
                        self.table.resolve(
                            &call,
                            Ended::Failed(Failed::shared(Shared::Unavailable, "down")),
                            now,
                        );
                        if self
                            .model
                            .get(&n)
                            .is_some_and(|model| model.call == call.number)
                        {
                            self.model_end(
                                n,
                                AttemptValue::failed(Failed::shared(Shared::Unavailable, "down")),
                            );
                        }
                    }
                }
                Step::BeginOwn { key: n, wanted } => {
                    let wanted = u64::from(wanted);
                    let epoch = self.table.epoch;
                    let call = self.table.begin_own(&key(n), wanted, epoch, now);
                    let visible = self.model_visible(n).cloned();
                    let open = visible.as_ref().is_some_and(Model::open);
                    let recorded = open || self.watched.contains(&n);
                    assert_eq!(call.is_some(), recorded);
                    if let Some(call) = call {
                        self.note_call(n, &call);
                        let same =
                            open && visible.as_ref().is_some_and(|model| model.wanted == wanted);
                        if !same {
                            self.model.insert(
                                n,
                                Model {
                                    call: call.number,
                                    wanted,
                                    epoch,
                                    phase: ModelPhase::Busy,
                                },
                            );
                        }
                    }
                }
                Step::SetWatched(ref keys) => {
                    let keys: HashSet<u8> = keys.iter().copied().collect();
                    let list: Vec<AttemptKey> = keys.iter().map(|n| key(*n)).collect();
                    let gone = self.table.set_watched(&list, now);
                    let expired: Vec<u8> = self
                        .model
                        .keys()
                        .copied()
                        .filter(|n| self.model_visible(*n).is_none())
                        .collect();
                    for n in expired {
                        self.model.remove(&n);
                    }
                    let mut dropped = HashSet::new();
                    let mut woken = HashSet::new();
                    for (n, model) in &mut self.model {
                        if let ModelPhase::Ended { seen, .. } = &mut model.phase {
                            if keys.contains(n) {
                                if !*seen {
                                    woken.insert(*n);
                                }
                                *seen = true;
                            } else if *seen {
                                dropped.insert(*n);
                            }
                        }
                    }
                    for n in &dropped {
                        self.model.remove(n);
                    }
                    let gone: HashSet<AttemptKey> = gone.into_iter().collect();
                    assert_eq!(
                        gone,
                        dropped.iter().chain(&woken).map(|n| key(*n)).collect()
                    );
                    self.watched = keys;
                }
                Step::NextEpoch => self.table.epoch += 1,
                Step::FailTaken(older) => {
                    let epoch = self.table.epoch - u64::from(older && self.table.epoch > 1);
                    let failed = Failed::shared(Shared::Unavailable, "run ended");
                    self.table.fail_epoch(
                        epoch,
                        |phase| matches!(phase, Phase::Busy),
                        &failed,
                        now,
                    );
                    let busy: Vec<u8> = self
                        .model
                        .iter()
                        .filter(|(_, m)| m.epoch == epoch && m.phase == ModelPhase::Busy)
                        .map(|(n, _)| *n)
                        .collect();
                    for n in busy {
                        self.model_end(n, AttemptValue::failed(failed.clone()));
                    }
                    for (n, model) in &self.model {
                        assert!(
                            !(model.epoch == epoch && model.phase == ModelPhase::Busy),
                            "key {n} is busy after fail_taken"
                        );
                    }
                }
                Step::FailOpen(older) => {
                    let epoch = self.table.epoch - u64::from(older && self.table.epoch > 1);
                    let failed = Failed::shared(Shared::Unavailable, "closed");
                    self.table.fail_epoch(epoch, |_| true, &failed, now);
                    let open: Vec<u8> = self
                        .model
                        .iter()
                        .filter(|(_, m)| m.epoch == epoch && m.open())
                        .map(|(n, _)| *n)
                        .collect();
                    for n in open {
                        self.model_end(n, AttemptValue::failed(failed.clone()));
                    }
                }
                Step::ExpireWaiting => {
                    self.table.expire_waiting(now);
                    let late: Vec<u8> = self
                        .model
                        .iter()
                        .filter(|(_, m)| matches!(m.phase, ModelPhase::Waiting(since) if since + WAIT <= now))
                        .map(|(n, _)| *n)
                        .collect();
                    for n in late {
                        let failed = Failed::shared(
                            Shared::Unavailable,
                            "the service did not come back in time",
                        );
                        self.model_end(n, AttemptValue::failed(failed));
                    }
                }
                Step::Advance(ms) => self.now += Duration::from_millis(u64::from(ms)),
                Step::Read(n) => {
                    let read = self.table.read(&key(n), now);
                    let expected = match self.model_visible(n).map(|model| &model.phase) {
                        None => AttemptValue::IDLE,
                        Some(ModelPhase::Waiting(_)) => AttemptValue::WAITING,
                        Some(ModelPhase::Busy) => AttemptValue::BUSY,
                        Some(ModelPhase::Ended { value, .. }) => value.clone(),
                    };
                    assert_eq!(read, expected, "read of {n}");
                }
            }
            self.wake();
        }

        fn check(&mut self) {
            let table = &self.table;
            let in_flight = table.entries.values().filter(|entry| entry.open()).count();
            let watched_ended = table
                .entries
                .iter()
                .filter(|(key, entry)| !entry.open() && table.watched.contains(*key))
                .count();
            assert!(
                table.entries.len() <= in_flight + watched_ended + UNSEEN_CAP,
                "len bound"
            );
            assert!(table.unseen.len() <= UNSEEN_CAP);
            for (key, _) in &table.unseen {
                assert!(
                    matches!(
                        table.entries.get(key).map(|e| &e.phase),
                        Some(Phase::Ended { seen: false, .. })
                    ),
                    "unseen means ended and not watched"
                );
            }
            for key in &table.dirty {
                assert!(table.watched.contains(key), "dirty is watched");
            }
            assert!(self.wakes_since_drain <= 1, "one wake between two drains");
            // a visible entry is the model's, and the other way round
            for n in 0..4_u8 {
                let real = table
                    .entries
                    .get(&key(n))
                    .filter(|entry| Table::visible(entry, self.now));
                assert_eq!(
                    real.is_some(),
                    self.model_visible(n).is_some(),
                    "key {n} present"
                );
                if let (Some(real), Some(model)) = (real, self.model_visible(n)) {
                    assert_eq!(real.call, model.call);
                    assert_eq!(real.wanted, model.wanted);
                }
            }
        }
    }

    proptest! {
        #[test]
        fn the_table_keeps_its_invariants_over_any_sequence(steps in steps()) {
            let mut world = World::new(Instant::now());
            for step in &steps {
                world.step(step);
                world.check();
                if matches!(step, Step::SetWatched(_)) {
                    // the UI drains what the services thread marked
                    world.table.take_dirty();
                    world.wakes_since_drain = 0;
                }
            }
            // what a long enough rest leaves: nothing but what is open
            world.now += GRACE;
            world.table.set_watched(&[], world.now);
            prop_assert!(world.table.entries.values().all(Entry::open));
            prop_assert!(world.table.unseen.is_empty());
        }
    }
}
