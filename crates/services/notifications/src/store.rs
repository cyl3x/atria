//! The notifications the actor keeps, and what each event does to them: the server's rules for
//! replacement, expiry, the history, and do-not-disturb, as pure functions of the event and the
//! time, so they're tested without a bus or a clock.
//!
//! The rules, in short:
//!
//! - **Arrival:** a notification pops up unless do-not-disturb is on and it isn't critical. One
//!   that replaces a notification the server still keeps (open or in the history) takes its place
//!   and id, and so does one whose `synchronous` tag and `app_name` match the newest open
//!   notification's; any other gets a new id.
//! - **Expiry:** a banner has its own deadline (the default for `-1` by urgency, none for 0 or a
//!   critical one), and a notification that arrives without a banner has none, unless it is
//!   transient. At the deadline the
//!   banner ends and the notification stays open with its actions, until the user dismisses it, its
//!   application closes it, or a cap closes it as expired (reason 1; it then stays in the history
//!   without its actions). A transient notification closes at the deadline with reason 1 and is
//!   dropped, banner or not.
//! - **Limit:** with `max` banners set, a banner that would be the one past it waits instead: not
//!   shown, no timer running, in arrival order. It shows once a slot is free, which a banner that
//!   starts to leave (any of the above, lingering rows included) frees, and its timer starts then,
//!   with its whole time and not the least a hold leaves. One that ends while it waits never
//!   shows: do-not-disturb, seen, a dismissal.
//! - **Hold:** while held, no deadline runs; on release each gets the time it had left, at least
//!   [`MIN_AFTER_HOLD`].
//! - **Dismiss** (the user) removes a notification from banners and history alike, closing it with
//!   reason 2 if it's still open. **`CloseNotification`** (the application) does the same with
//!   reason 3.
//! - **An action or a reply** is sent to the application; unless the notification is resident,
//!   it's then removed and closed with reason 2, as it has been dealt with.
//! - **Seen** (the user looked at them elsewhere) ends every banner, critical ones too, without
//!   closing anything: actions still work.
//! - **Linger:** while a `NotificationLinger` is placed, a banner that leaves (any of the above,
//!   and a cap closing it) stays in the banner list, in its place, for the linger, marked as
//!   leaving. One that was removed from the history stays as an entry of no history (`ghost`)
//!   until then. Holding the banners doesn't affect it, and a replacement starts a current banner
//!   again.
//! - **Do-not-disturb** ends every banner but critical ones when it's turned on; turning it off
//!   pops nothing up again.
//! - **Ids** are reserved in blocks: what is saved is the end of the block ids are handed out
//!   of, so a process that dies unsaved never hands an id out again. The block after it is
//!   reserved, and [`Store::take_reservation`] says it is to be saved, when the last id of a
//!   block is used.

use std::time::{Duration, SystemTime};

use tokio::time::Instant;
use tracing::debug;

use crate::hints::{Expiry, Incoming, Origin};
use crate::settings::SettingsFile;
use crate::state::{Image, Notification, NotificationId, NotificationsState, Urgency};

/// How long a low-urgency banner stays without a timeout of its own (`expire_timeout` -1).
pub(crate) const LOW_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a normal-urgency banner stays without a timeout of its own. Critical ones stay.
pub(crate) const NORMAL_TIMEOUT: Duration = Duration::from_secs(10);

/// What a config sets about banners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BannerRules {
    /// How long a low-urgency banner without a timeout of its own stays.
    pub(crate) low: Duration,
    /// How long a normal-urgency one does.
    pub(crate) normal: Duration,
    /// How many banners show at once; 0 for no limit.
    pub(crate) max: usize,
}

impl Default for BannerRules {
    fn default() -> Self {
        Self {
            low: LOW_TIMEOUT,
            normal: NORMAL_TIMEOUT,
            max: 0,
        }
    }
}

/// The least a deadline has left once a hold ends: a banner shouldn't vanish the moment it's
/// released.
pub(crate) const MIN_AFTER_HOLD: Duration = Duration::from_secs(2);

/// How many ids one saved reservation covers.
const ID_BLOCK: u32 = 1024;

/// How many closed notifications the history keeps; the oldest go first. Open ones always stay:
/// their applications may still act on them.
pub(crate) const HISTORY: usize = 100;

/// How many notifications may be open at once. Over it, the oldest non-critical one closes as
/// expired.
pub(crate) const MAX_OPEN: usize = 64;

/// How many of them one sender may have open.
pub(crate) const MAX_OPEN_PER_SENDER: usize = 16;

/// Why a notification was closed, as `NotificationClosed` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    Expired,
    Dismissed,
    /// By `CloseNotification`.
    Closed,
}

impl Reason {
    /// The reason's number in the specification.
    pub(crate) fn code(self) -> u32 {
        match self {
            Self::Expired => 1,
            Self::Dismissed => 2,
            Self::Closed => 3,
        }
    }
}

/// A signal the server is to emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Signal {
    Closed(NotificationId, Reason),
    /// Sent before [`ActionInvoked`](Self::ActionInvoked) when the action comes with a token.
    ActivationToken(NotificationId, String),
    ActionInvoked(NotificationId, String),
    Replied(NotificationId, String),
}

/// A signal and the bus connection it goes to: the one that sent the notification, and no other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outgoing {
    /// The sender's unique bus name.
    pub(crate) to: String,
    pub(crate) signal: Signal,
}

#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per fact a config or the store reads"
)]
struct Entry {
    notification: Notification,
    /// The unique bus name that sent it; `None` for the shell's own, which nobody is told about.
    sender: Option<String>,
    /// Whether the application may still hear about it: not yet closed. A closed entry is history.
    open: bool,
    resident: bool,
    transient: bool,
    /// The `synchronous` tag it came with.
    tag: Option<String>,
    /// When its banner ends, or for a transient notification, when it closes.
    deadline: Option<Deadline>,
    /// When its row stops lingering in the banner list, after its banner left.
    leaving: Option<Instant>,
    /// Whether its banner waits for a slot: it shows later, and its deadline holds its whole time.
    queued: bool,
    /// Whether it's only the lingering row of a notification that was removed: in no history, and
    /// nothing to act on.
    ghost: bool,
}

/// A deadline that runs, or waits while the banners are held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deadline {
    At(Instant),
    /// What's left of it, while held.
    Left(Duration),
}

#[derive(Debug)]
pub(crate) struct Store {
    /// Newest first.
    entries: Vec<Entry>,
    /// Never 0.
    next_id: u32,
    /// The end of the reserved block: the id `next_id` reaches when the block is used up, which is
    /// what the settings hold.
    reserved: u32,
    /// How many ids of the block are left.
    left: u32,
    /// Whether the reserved block is not yet saved.
    unsaved: bool,
    do_not_disturb: bool,
    /// Whether the deadlines wait.
    held: bool,
    /// How long a banner that left stays in the banner list; zero for not at all.
    linger: Duration,
    rules: BannerRules,
}

impl Store {
    /// The store with the saved settings and no notifications. Its first block of ids is reserved
    /// but not saved: [`take_reservation`](Self::take_reservation) says so.
    pub(crate) fn from_settings(settings: &SettingsFile) -> Self {
        let mut store = Self {
            entries: Vec::new(),
            next_id: settings.next_id.max(1),
            reserved: 0,
            left: 0,
            unsaved: false,
            do_not_disturb: settings.do_not_disturb,
            held: false,
            linger: Duration::ZERO,
            rules: BannerRules::default(),
        };
        store.reserve();
        store
    }

    /// What's saved: the end of the reserved block of ids, and do-not-disturb.
    pub(crate) fn to_settings(&self) -> SettingsFile {
        SettingsFile {
            next_id: self.reserved,
            do_not_disturb: self.do_not_disturb,
        }
    }

    /// Whether a reserved block of ids is waiting to be saved; true once per block.
    pub(crate) fn take_reservation(&mut self) -> bool {
        std::mem::take(&mut self.unsaved)
    }

    /// Reserves the block of ids that starts at `next_id`.
    fn reserve(&mut self) {
        self.reserved = after(self.next_id, ID_BLOCK);
        self.left = ID_BLOCK;
        self.unsaved = true;
    }

    pub(crate) fn snapshot(&self, serving: bool) -> NotificationsState {
        NotificationsState {
            notifications: self
                .entries
                .iter()
                .filter(|entry| !entry.ghost)
                .map(|entry| entry.notification.clone())
                .collect(),
            banners: self
                .entries
                .iter()
                .filter(|entry| entry.notification.banner || entry.leaving.is_some())
                .map(|entry| Notification {
                    leaving: entry.leaving.is_some(),
                    ..entry.notification.clone()
                })
                .collect(),
            do_not_disturb: self.do_not_disturb,
            do_not_disturb_lease: None,
            serving,
        }
    }

    /// Adds `incoming`, which arrived at `now` (`timestamp` on the wall clock), or replaces the
    /// notification it names. Returns its id.
    pub(crate) fn notify(
        &mut self,
        incoming: Incoming,
        now: Instant,
        timestamp: SystemTime,
    ) -> NotificationId {
        // `notify-send -r` is a new connection each time, so the app name stands in for the
        // sender, but not for a sandboxed one: any sandboxed app can claim any name. The shell's
        // own notifications (no sender) are never replaced from the bus.
        let replaceable = |entry: &Entry| {
            incoming.sender.is_some()
                && entry.sender.is_some()
                && entry.notification.app_name == incoming.app_name
                && (incoming.origin != Origin::SandboxedApp || entry.sender == incoming.sender)
        };
        let replaced = incoming
            .replaces
            .filter(|&id| self.find(id).is_some_and(replaceable))
            .or_else(|| {
                let tag = incoming.tag.as_ref()?;
                self.entries
                    .iter()
                    .find(|entry| {
                        entry.open && entry.tag.as_ref() == Some(tag) && replaceable(entry)
                    })
                    .map(|entry| entry.notification.id)
            });
        let id = replaced.unwrap_or_else(|| self.fresh_id());
        let critical = incoming.urgency == Urgency::Critical;
        let wanted = critical || !self.do_not_disturb;
        // the banner this one replaces gives its slot to it
        let others = self
            .entries
            .iter()
            .filter(|entry| entry.notification.banner && entry.notification.id != id)
            .count();
        let queued = wanted && self.rules.max > 0 && others >= self.rules.max;
        let banner = wanted && !queued;
        let timeout = match incoming.expiry {
            _ if critical => None,
            Expiry::Never => None,
            Expiry::Default => self.default_timeout(incoming.urgency),
            Expiry::After(timeout) => Some(timeout),
        };
        // without a banner only a transient notification has anything to end
        let deadline = timeout
            .filter(|_| wanted || incoming.transient)
            .and_then(|timeout| {
                if self.held || queued {
                    Some(Deadline::Left(timeout))
                } else {
                    now.checked_add(timeout).map(Deadline::At)
                }
            });
        let entry = Entry {
            sender: incoming.sender,
            notification: Notification {
                id,
                app_name: incoming.app_name,
                app_icon: incoming.app_icon,
                summary: incoming.summary,
                body: incoming.body,
                actions: incoming.actions,
                urgency: incoming.urgency,
                timestamp,
                image: incoming.image,
                reply: incoming.reply,
                desktop_entry: incoming.desktop_entry,
                progress: incoming.progress,
                category: incoming.category,
                banner,
                leaving: false,
                own: incoming.origin == Origin::Shell,
            },
            open: true,
            resident: incoming.resident,
            transient: incoming.transient,
            tag: incoming.tag,
            deadline,
            leaving: None,
            queued,
            ghost: false,
        };
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|existing| existing.notification.id == id)
        {
            *existing = entry;
        } else {
            self.entries.insert(0, entry);
            self.trim();
        }
        self.promote(now);
        id
    }

    /// Shows the waiting banners, oldest first, while there are slots: each starts its timer with
    /// its whole time, or keeps it waiting while the banners are held.
    fn promote(&mut self, now: Instant) {
        let mut showing = self
            .entries
            .iter()
            .filter(|entry| entry.notification.banner)
            .count();
        let held = self.held;
        while self.rules.max == 0 || showing < self.rules.max {
            // newest first: the last one waiting arrived first
            let Some(entry) = self.entries.iter_mut().rev().find(|entry| entry.queued) else {
                return;
            };
            entry.queued = false;
            entry.notification.banner = true;
            if let (Some(Deadline::Left(left)), false) = (entry.deadline, held) {
                entry.deadline = now.checked_add(left).map(Deadline::At);
            }
            showing += 1;
        }
    }

    /// Drops the oldest closed notifications beyond [`HISTORY`].
    fn trim(&mut self) {
        // newest first: the first closed ones are the ones to keep
        let mut kept = 0;
        self.entries.retain(|entry| {
            entry.open || entry.ghost || {
                kept += 1;
                kept <= HISTORY
            }
        });
    }

    /// `CloseNotification` from `sender`: removes the notification. `None` when the server doesn't
    /// keep it, or `sender` isn't the one that sent it.
    pub(crate) fn close(
        &mut self,
        id: NotificationId,
        sender: Option<&str>,
        now: Instant,
    ) -> Option<Vec<Outgoing>> {
        let index = self.position(id)?;
        let entry = self.entries.get(index)?;
        if sender.is_none() || entry.sender.as_deref() != sender {
            return None;
        }
        let entry = self.remove(index, now);
        self.promote(now);
        Some(closed_if_open(&entry, Reason::Closed).into_iter().collect())
    }

    /// The user dismisses the notification: it's removed, banner and history.
    pub(crate) fn dismiss(&mut self, id: NotificationId, now: Instant) -> Vec<Outgoing> {
        let Some(index) = self.position(id) else {
            return Vec::new();
        };
        let signals = closed_if_open(&self.remove(index, now), Reason::Dismissed)
            .into_iter()
            .collect();
        self.promote(now);
        signals
    }

    pub(crate) fn dismiss_all(&mut self, now: Instant) -> Vec<Outgoing> {
        self.remove_where(now, |_| true)
    }

    /// The user dismisses every notification in the group of notification `id`. Nothing happens
    /// for an unknown id.
    pub(crate) fn dismiss_group(&mut self, id: NotificationId, now: Instant) -> Vec<Outgoing> {
        let Some(key) = self
            .find(id)
            .map(|entry| entry.notification.group_key().to_owned())
        else {
            return Vec::new();
        };
        self.remove_where(now, |entry| entry.notification.group_key() == key)
    }

    /// The user invokes the action keyed `key`, with an activation token for the window it may
    /// raise. Nothing happens when the notification doesn't offer the action (anymore).
    pub(crate) fn invoke(
        &mut self,
        id: NotificationId,
        key: &str,
        activation_token: Option<String>,
        now: Instant,
    ) -> Vec<Outgoing> {
        let Some(index) = self.position(id) else {
            return Vec::new();
        };
        let Some(entry) = self.entries.get(index) else {
            return Vec::new();
        };
        if !entry
            .notification
            .actions
            .iter()
            .any(|action| action.key == key)
        {
            return Vec::new();
        }
        let resident = entry.resident;
        let mut signals = Vec::new();
        if let Some(token) = activation_token {
            signals.extend(entry.tell(Signal::ActivationToken(id, token)));
        }
        signals.extend(entry.tell(Signal::ActionInvoked(id, key.to_owned())));
        if !resident {
            signals.extend(entry.tell(Signal::Closed(id, Reason::Dismissed)));
            self.remove(index, now);
            self.promote(now);
        }
        signals
    }

    /// The user sends `text` as the inline reply. Nothing happens when the notification doesn't
    /// offer one (anymore).
    pub(crate) fn reply(
        &mut self,
        id: NotificationId,
        text: String,
        now: Instant,
    ) -> Vec<Outgoing> {
        let Some(index) = self.position(id) else {
            return Vec::new();
        };
        let Some(entry) = self.entries.get(index) else {
            return Vec::new();
        };
        if entry.notification.reply.is_none() {
            return Vec::new();
        }
        let resident = entry.resident;
        let mut signals: Vec<_> = entry.tell(Signal::Replied(id, text)).into_iter().collect();
        if !resident {
            signals.extend(entry.tell(Signal::Closed(id, Reason::Dismissed)));
            self.remove(index, now);
            self.promote(now);
        }
        signals
    }

    /// Ends what's due at `now`: banners end, transient notifications close, and rows that
    /// lingered long enough go.
    pub(crate) fn expire(&mut self, now: Instant) -> Vec<Outgoing> {
        let mut signals = Vec::new();
        let linger = self.linger;
        for entry in &mut self.entries {
            if matches!(entry.leaving, Some(until) if until <= now) {
                entry.leaving = None;
            }
            if !matches!(entry.deadline, Some(Deadline::At(at)) if at <= now) {
                continue;
            }
            entry.deadline = None;
            entry.leave(linger, now);
            if entry.transient && !entry.resident {
                signals.extend(entry.close_as_expired(linger, now));
            }
        }
        self.drop_closed_transients();
        self.entries
            .retain(|entry| !entry.ghost || entry.leaving.is_some());
        self.promote(now);
        signals
    }

    /// Holds the deadlines while `held`, or lets them run again at `now`, each with what it had
    /// left and at least [`MIN_AFTER_HOLD`].
    pub(crate) fn set_held(&mut self, held: bool, now: Instant) {
        if held == self.held {
            return;
        }
        self.held = held;
        for entry in &mut self.entries {
            entry.deadline = match entry.deadline {
                Some(Deadline::At(at)) if held => {
                    Some(Deadline::Left(at.saturating_duration_since(now)))
                }
                Some(Deadline::Left(left)) if !held && !entry.queued => {
                    now.checked_add(left.max(MIN_AFTER_HOLD)).map(Deadline::At)
                }
                other => other,
            };
        }
    }

    /// Closes as expired the oldest open notifications while `sender` has more than
    /// [`MAX_OPEN_PER_SENDER`] open, or all senders more than [`MAX_OPEN`]: a flood of
    /// notifications that never expire would otherwise grow without end.
    ///
    /// The oldest non-critical one of those that count goes first; when all are critical, the
    /// oldest of `sender`'s own, so a flood of critical ones only costs its sender.
    pub(crate) fn trim_open(&mut self, sender: Option<&str>, now: Instant) -> Vec<Outgoing> {
        let mut signals = Vec::new();
        while let Some(index) = self.overflow_victim(sender) {
            if let Some(entry) = self.entries.get_mut(index) {
                debug!(id = %entry.notification.id, "closing the oldest open notification over the cap");
                signals.extend(entry.close_as_expired(self.linger, now));
            }
        }
        self.drop_closed_transients();
        self.promote(now);
        signals
    }

    fn overflow_victim(&self, sender: Option<&str>) -> Option<usize> {
        let mine = |entry: &Entry| sender.is_some() && entry.sender.as_deref() == sender;
        let open = self.entries.iter().filter(|entry| entry.open);
        let open_mine = open.clone().filter(|entry| mine(entry)).count();
        let sender_over = open_mine > MAX_OPEN_PER_SENDER;
        if !sender_over && open.count() <= MAX_OPEN {
            return None;
        }
        // oldest first: the entries are newest first
        let oldest = |wanted: &dyn Fn(&Entry) -> bool| {
            self.entries
                .iter()
                .rposition(|entry| entry.open && (!sender_over || mine(entry)) && wanted(entry))
        };
        oldest(&|entry| entry.notification.urgency != Urgency::Critical)
            .or_else(|| oldest(&|entry| mine(entry)))
    }

    /// How long a banner stays when its application names no timeout; `None` for never.
    fn default_timeout(&self, urgency: Urgency) -> Option<Duration> {
        match urgency {
            Urgency::Low => Some(self.rules.low),
            Urgency::Normal => Some(self.rules.normal),
            Urgency::Critical => None,
        }
    }

    /// Ends every banner, keeping the notifications open. A transient one still closes at its
    /// deadline; the other deadlines end with the banner.
    pub(crate) fn mark_seen(&mut self, now: Instant) {
        let linger = self.linger;
        for entry in &mut self.entries {
            entry.end_banner(linger, now);
        }
    }

    /// Sets what a config says about banners: new banners take the timeouts, and the limit
    /// applies to the ones that show from now on, so a lower one keeps the showing ones.
    pub(crate) fn set_rules(&mut self, rules: BannerRules, now: Instant) {
        self.rules = rules;
        self.promote(now);
    }

    /// Sets how long a banner that left stays in the banner list; rows already leaving keep their
    /// time.
    pub(crate) fn set_linger(&mut self, linger: Duration) {
        self.linger = linger;
    }

    pub(crate) fn do_not_disturb(&self) -> bool {
        self.do_not_disturb
    }

    pub(crate) fn set_do_not_disturb(&mut self, enabled: bool, now: Instant) {
        self.do_not_disturb = enabled;
        if enabled {
            let linger = self.linger;
            for entry in &mut self.entries {
                if entry.notification.urgency != Urgency::Critical {
                    entry.end_banner(linger, now);
                }
            }
            self.promote(now);
        }
    }

    /// The earliest deadline or end of a lingering row, if any; deadlines don't count while held.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .iter()
            .flat_map(|entry| {
                let deadline = match entry.deadline {
                    Some(Deadline::At(at)) => Some(at),
                    _ => None,
                };
                [deadline, entry.leaving]
            })
            .flatten()
            .min()
    }

    /// The notification `id`, not a lingering row of a removed one.
    fn find(&self, id: NotificationId) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.notification.id == id && !entry.ghost)
    }

    fn position(&self, id: NotificationId) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.notification.id == id && !entry.ghost)
    }

    /// Removes the entry at `index` from the notifications, and returns it. Its banner row stays
    /// as a ghost for the linger when its banner was showing or was already leaving.
    fn remove(&mut self, index: usize, now: Instant) -> Entry {
        let entry = self.entries.remove(index);
        if let Some(ghost) = entry.clone().into_ghost(self.linger, now) {
            self.entries.insert(index, ghost);
        }
        entry
    }

    /// Removes every entry `chosen` picks as [`remove`](Self::remove) does, in one pass, and
    /// returns what the senders are told of them (reason 2).
    fn remove_where(&mut self, now: Instant, chosen: impl Fn(&Entry) -> bool) -> Vec<Outgoing> {
        let mut signals = Vec::new();
        let mut kept = Vec::with_capacity(self.entries.len());
        for entry in std::mem::take(&mut self.entries) {
            if !chosen(&entry) {
                kept.push(entry);
                continue;
            }
            signals.extend(closed_if_open(&entry, Reason::Dismissed));
            kept.extend(entry.into_ghost(self.linger, now));
        }
        self.entries = kept;
        self.promote(now);
        signals
    }

    /// Drops the transient notifications that closed; one whose banner is leaving stays as a ghost.
    fn drop_closed_transients(&mut self) {
        for entry in &mut self.entries {
            if !entry.open && entry.transient && entry.leaving.is_some() {
                entry.ghost = true;
            }
        }
        self.entries
            .retain(|entry| entry.open || !entry.transient || entry.ghost);
    }

    /// The next id that's not 0 and not in use, wrapping around after `u32::MAX`.
    fn fresh_id(&mut self) -> NotificationId {
        loop {
            let id = NotificationId(self.next_id);
            self.next_id = after(self.next_id, 1);
            self.left = self.left.saturating_sub(1);
            if self.left == 0 {
                self.reserve();
            }
            if !self.entries.iter().any(|entry| entry.notification.id == id) {
                return id;
            }
        }
    }
}

/// The id `count` ids after `id`, wrapping from `u32::MAX` to 1: 0 is never an id.
fn after(id: u32, count: u32) -> u32 {
    let sum = u64::from(id) + u64::from(count);
    let last = u64::from(u32::MAX);
    u32::try_from(if sum > last { sum - last } else { sum }).unwrap_or(1)
}

impl Entry {
    /// Ends the banner, leaving for `linger` when it was showing. What's left of the deadline goes
    /// with it, except a transient notification's: that one still closes.
    fn end_banner(&mut self, linger: Duration, now: Instant) {
        self.leave(linger, now);
        if !self.transient {
            self.deadline = None;
        }
    }

    /// The banner is no more, and its row lingers for `linger` if it was showing.
    fn leave(&mut self, linger: Duration, now: Instant) {
        self.queued = false;
        if self.notification.banner && !linger.is_zero() {
            self.leaving = now.checked_add(linger);
        }
        self.notification.banner = false;
    }

    /// What's left of the entry once it's removed from the notifications: its lingering row, or
    /// nothing when it has none.
    fn into_ghost(mut self, linger: Duration, now: Instant) -> Option<Self> {
        self.leave(linger, now);
        self.leaving?;
        self.ghost = true;
        self.open = false;
        self.deadline = None;
        Some(self)
    }

    /// Closes the entry as expired: it stays in the history without its actions and, unlike one
    /// that was news, without its pixels. `None` for a notification of the shell's own.
    fn close_as_expired(&mut self, linger: Duration, now: Instant) -> Option<Outgoing> {
        self.open = false;
        self.deadline = None;
        self.leave(linger, now);
        self.notification.actions.clear();
        self.notification.reply = None;
        // a picture's pixels stay only while it's news: a history of them is megabytes
        if matches!(self.notification.image, Some(Image::Pixels(_))) {
            self.notification.image = None;
        }
        self.tell(Signal::Closed(self.notification.id, Reason::Expired))
    }

    /// `signal` for the sender, or nothing for a notification of the shell's own.
    fn tell(&self, signal: Signal) -> Option<Outgoing> {
        Some(Outgoing {
            to: self.sender.clone()?,
            signal,
        })
    }
}

fn closed_if_open(entry: &Entry, reason: Reason) -> Option<Outgoing> {
    entry
        .open
        .then(|| entry.tell(Signal::Closed(entry.notification.id, reason)))
        .flatten()
}

#[cfg(test)]
mod tests {
    use crate::state::{Action, Icon, InlineReply, Pixels};
    use std::assert_matches;

    use super::*;

    fn store() -> Store {
        Store::from_settings(&SettingsFile::default())
    }

    fn incoming(summary: &str) -> Incoming {
        Incoming {
            replaces: None,
            sender: Some(SENDER.into()),
            origin: Origin::App,
            app_name: "app".into(),
            app_icon: None,
            summary: summary.into(),
            body: String::new(),
            actions: vec![Action {
                key: "default".into(),
                label: "Open".into(),
            }],
            reply: Some(InlineReply {
                label: "Send".into(),
                placeholder: String::new(),
            }),
            urgency: Urgency::Normal,
            image: None,
            desktop_entry: None,
            resident: false,
            transient: false,
            tag: None,
            expiry: Expiry::Default,
            progress: None,
            category: String::new(),
        }
    }

    fn notify(store: &mut Store, incoming: Incoming, now: Instant) -> NotificationId {
        store.notify(incoming, now, SystemTime::UNIX_EPOCH)
    }

    fn summaries(store: &Store) -> Vec<String> {
        store
            .snapshot(true)
            .notifications
            .into_iter()
            .map(|notification| notification.summary)
            .collect()
    }

    fn get(store: &Store, id: NotificationId) -> Notification {
        store
            .snapshot(true)
            .notifications
            .into_iter()
            .find(|notification| notification.id == id)
            .unwrap()
    }

    const SENDER: &str = ":1.1";

    /// Closes every open notification as a cap would: it stays in the history without its actions.
    fn close_all_as_expired(store: &mut Store) {
        for entry in &mut store.entries {
            entry.close_as_expired(Duration::ZERO, Instant::now());
        }
    }

    fn to_sender(signal: Signal) -> Outgoing {
        Outgoing {
            to: SENDER.into(),
            signal,
        }
    }

    fn closed(id: NotificationId, reason: Reason) -> Outgoing {
        to_sender(Signal::Closed(id, reason))
    }

    #[test]
    fn the_history_keeps_the_newest_closed_and_every_open_one() {
        let mut store = store();
        let now = Instant::now();
        for index in 0..(HISTORY + 10) {
            store.notify(incoming(&format!("{index}")), now, SystemTime::UNIX_EPOCH);
        }
        close_all_as_expired(&mut store);
        // one still open
        store.notify(incoming("open"), now, SystemTime::UNIX_EPOCH);
        let state = store.snapshot(true);
        assert_eq!(state.notifications.len(), HISTORY + 1);
        assert_eq!(state.notifications[0].summary, "open");
        assert_eq!(state.notifications[1].summary, format!("{}", HISTORY + 9));
        assert_eq!(state.notifications[HISTORY].summary, "10");
    }

    #[test]
    fn a_closed_notification_loses_its_pixels_but_not_its_icon() {
        let mut store = store();
        let now = Instant::now();
        let mut with_pixels = incoming("pixels");
        with_pixels.image = Some(Image::Pixels(Pixels::new(1, 1, &[0; 4]).unwrap()));
        let mut with_icon = incoming("icon");
        with_icon.image = Some(Image::Icon(Icon::Name("mail".into())));
        store.notify(with_pixels, now, SystemTime::UNIX_EPOCH);
        store.notify(with_icon, now, SystemTime::UNIX_EPOCH);
        close_all_as_expired(&mut store);
        let images: Vec<_> = store
            .snapshot(true)
            .notifications
            .into_iter()
            .map(|notification| notification.image)
            .collect();
        assert_eq!(images, [Some(Image::Icon(Icon::Name("mail".into()))), None]);
    }

    fn own(summary: &str, urgency: Urgency) -> Incoming {
        Incoming::own(summary.into(), String::new(), "mail", urgency)
    }

    #[test]
    fn an_own_notification_is_a_row_with_the_urgencys_expiry_and_no_actions() {
        let mut store = store();
        let now = Instant::now();
        let normal = notify(&mut store, own("normal", Urgency::Normal), now);
        let critical = notify(&mut store, own("critical", Urgency::Critical), now);
        let row = get(&store, normal);
        assert_eq!(row.app_name, "atria");
        assert_eq!(row.app_icon, Some(Icon::Name("mail".into())));
        assert!(row.actions.is_empty() && row.reply.is_none() && row.banner);
        assert_eq!(store.next_deadline(), Some(now + NORMAL_TIMEOUT));
        // only the critical one is left once the default timeout ran out
        store.expire(now + NORMAL_TIMEOUT);
        assert!(!get(&store, normal).banner);
        assert!(get(&store, critical).banner);
        assert_eq!(store.next_deadline(), None);
    }

    #[test]
    fn an_own_notification_is_held_back_by_do_not_disturb_unless_critical() {
        let mut store = store();
        let now = Instant::now();
        store.set_do_not_disturb(true, now);
        let quiet = notify(&mut store, own("quiet", Urgency::Low), now);
        let loud = notify(&mut store, own("loud", Urgency::Critical), now);
        assert!(!get(&store, quiet).banner);
        assert!(get(&store, loud).banner);
    }

    #[test]
    fn dismissing_a_group_removes_only_its_notifications_and_closes_the_open_ones() {
        let mut store = store();
        let now = Instant::now();
        let mut other = incoming("other");
        other.app_name = "other".into();
        let a = notify(&mut store, incoming("a"), now);
        notify(&mut store, other, now);
        notify(&mut store, incoming("b"), now);
        // closed already: history, nothing left to tell
        close_all_as_expired(&mut store);
        store.notify(incoming("d"), now + NORMAL_TIMEOUT, SystemTime::UNIX_EPOCH);
        let signals = store.dismiss_group(a, now);
        assert_eq!(signals.len(), 1);
        assert_matches!(signals[0].signal, Signal::Closed(_, Reason::Dismissed));
        assert_eq!(summaries(&store), ["other"]);
        assert_eq!(store.dismiss_group(a, now), Vec::<Outgoing>::new());
    }

    #[test]
    fn a_group_is_its_desktop_entry_not_its_app_name() {
        let mut store = store();
        let now = Instant::now();
        let mut first = incoming("first");
        first.desktop_entry = Some("one.desktop".into());
        let mut second = incoming("second");
        second.desktop_entry = Some("two.desktop".into());
        let one = notify(&mut store, first, now);
        notify(&mut store, second, now);
        let signals = store.dismiss_group(one, now);
        assert_eq!(signals.len(), 1);
        assert_eq!(summaries(&store), ["second"]);
    }

    #[test]
    fn one_desktop_entry_under_two_app_names_is_one_group() {
        let mut store = store();
        let now = Instant::now();
        let mut first = incoming("first");
        first.desktop_entry = Some("one.desktop".into());
        let mut second = incoming("second");
        second.app_name = "renamed".into();
        second.desktop_entry = Some("one.desktop".into());
        let mut third = incoming("third");
        third.app_name = "renamed".into();
        let one = notify(&mut store, first, now);
        notify(&mut store, second, now);
        notify(&mut store, third, now);
        let signals = store.dismiss_group(one, now);
        assert_eq!(signals.len(), 2);
        assert_eq!(summaries(&store), ["third"]);
    }

    #[test]
    fn dismissing_the_group_of_an_unknown_id_does_nothing() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        assert_eq!(
            store.dismiss_group(NotificationId(id.0 + 100), now),
            Vec::<Outgoing>::new()
        );
        assert_eq!(summaries(&store), ["a"]);
    }

    #[test]
    fn ids_start_at_1_and_the_newest_comes_first() {
        let mut store = store();
        let now = Instant::now();
        assert_eq!(notify(&mut store, incoming("a"), now), NotificationId(1));
        assert_eq!(notify(&mut store, incoming("b"), now), NotificationId(2));
        assert_eq!(summaries(&store), ["b", "a"]);
    }

    #[test]
    fn ids_wrap_around_skipping_0_and_those_in_use() {
        let mut store = Store::from_settings(&SettingsFile {
            next_id: u32::MAX,
            ..SettingsFile::default()
        });
        let now = Instant::now();
        assert_eq!(
            notify(&mut store, incoming("a"), now),
            NotificationId(u32::MAX)
        );
        assert_eq!(notify(&mut store, incoming("b"), now), NotificationId(1));
        store.next_id = u32::MAX;
        assert_eq!(notify(&mut store, incoming("c"), now), NotificationId(2));
    }

    #[test]
    fn a_replacement_keeps_the_id_and_the_place_and_takes_everything_else() {
        let mut store = store();
        let now = Instant::now();
        let first = notify(&mut store, incoming("first"), now);
        notify(&mut store, incoming("second"), now);
        let mut update = incoming("first, updated");
        update.replaces = Some(first);
        update.actions = vec![Action {
            key: "default".into(),
            label: "Open the update".into(),
        }];
        assert_eq!(notify(&mut store, update, now), first);
        assert_eq!(summaries(&store), ["second", "first, updated"]);
        assert_eq!(get(&store, first).actions[0].label, "Open the update");
    }

    #[test]
    fn replacing_an_unknown_id_is_a_new_notification() {
        let mut store = store();
        let mut update = incoming("a");
        update.replaces = Some(NotificationId(42));
        assert_eq!(
            notify(&mut store, update, Instant::now()),
            NotificationId(1)
        );
    }

    #[test]
    fn replacing_restarts_the_timeout_and_reopens_a_closed_one() {
        let mut store = store();
        let start = Instant::now();
        let id = notify(&mut store, incoming("a"), start);
        let expired = start + NORMAL_TIMEOUT;
        close_all_as_expired(&mut store);

        let mut update = incoming("a again");
        update.replaces = Some(id);
        notify(&mut store, update, expired);
        let again = get(&store, id);
        assert!(again.banner);
        assert_eq!(again.actions.len(), 1);
        assert_eq!(store.next_deadline(), Some(expired + NORMAL_TIMEOUT));
    }

    #[test]
    fn deadlines_follow_the_timeout_and_urgency() {
        let mut store = store();
        let now = Instant::now();
        let mut explicit = incoming("explicit");
        explicit.expiry = Expiry::After(Duration::from_millis(1500));
        notify(&mut store, explicit, now);
        assert_eq!(
            store.next_deadline(),
            Some(now + Duration::from_millis(1500))
        );

        let mut store = Store::from_settings(&SettingsFile::default());
        notify(&mut store, incoming("default"), now);
        assert_eq!(store.next_deadline(), Some(now + NORMAL_TIMEOUT));

        let mut store = Store::from_settings(&SettingsFile::default());
        let mut never = incoming("never");
        never.expiry = Expiry::Never;
        notify(&mut store, never, now);
        let mut critical = incoming("critical");
        critical.urgency = Urgency::Critical;
        critical.expiry = Expiry::After(Duration::from_secs(1));
        notify(&mut store, critical, now);
        assert_eq!(store.next_deadline(), None);
    }

    #[test]
    fn expiry_ends_the_banner_and_leaves_the_notification_open_with_its_actions() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);

        assert_eq!(store.expire(now + NORMAL_TIMEOUT / 2), []);
        assert!(get(&store, id).banner);

        assert_eq!(store.expire(now + NORMAL_TIMEOUT), []);
        let expired = get(&store, id);
        assert!(!expired.banner);
        assert_eq!(expired.actions.len(), 1);
        assert!(expired.reply.is_some());
        assert_eq!(store.next_deadline(), None);
        assert_eq!(open_count(&store), 1);

        // the user can still act on it, and its sender can still close it
        assert_eq!(
            store.invoke(id, "default", None, now),
            [
                to_sender(Signal::ActionInvoked(id, "default".into())),
                closed(id, Reason::Dismissed)
            ]
        );
        let other = notify(&mut store, incoming("b"), now);
        store.expire(now + NORMAL_TIMEOUT);
        assert_eq!(
            store.close(other, Some(SENDER), now),
            Some(vec![closed(other, Reason::Closed)])
        );
    }

    #[test]
    fn a_resident_notification_only_loses_its_banner_at_expiry() {
        let mut store = store();
        let now = Instant::now();
        let mut resident = incoming("resident");
        resident.resident = true;
        let id = notify(&mut store, resident, now);

        assert_eq!(store.expire(now + NORMAL_TIMEOUT), []);
        let after = get(&store, id);
        assert!(!after.banner);
        assert_eq!(after.actions.len(), 1);
        assert_eq!(
            store.invoke(id, "default", None, now),
            [to_sender(Signal::ActionInvoked(id, "default".into()))]
        );
        assert_eq!(summaries(&store), ["resident"]);
        assert_eq!(store.dismiss(id, now), [closed(id, Reason::Dismissed)]);
    }

    #[test]
    fn a_transient_notification_closes_at_its_deadline_and_leaves_no_history() {
        let mut store = store();
        let now = Instant::now();
        let mut transient = incoming("transient");
        transient.transient = true;
        let id = notify(&mut store, transient, now);
        notify(&mut store, incoming("kept"), now);
        assert_eq!(summaries(&store), ["kept", "transient"]);

        let signals = store.expire(now + NORMAL_TIMEOUT);
        assert_eq!(signals, [closed(id, Reason::Expired)]);
        assert_eq!(summaries(&store), ["kept"]);
    }

    #[test]
    fn a_notification_that_arrives_under_do_not_disturb_has_no_deadline_unless_transient() {
        let mut store = store();
        let now = Instant::now();
        store.set_do_not_disturb(true, now);
        let quiet = notify(&mut store, incoming("quiet"), now);
        assert!(!get(&store, quiet).banner);
        assert_eq!(store.next_deadline(), None);
        assert_eq!(store.expire(now + 10 * NORMAL_TIMEOUT), []);
        assert_eq!(open_count(&store), 1);

        let mut transient = incoming("transient");
        transient.transient = true;
        let gone = notify(&mut store, transient, now);
        assert_eq!(store.next_deadline(), Some(now + NORMAL_TIMEOUT));
        assert_eq!(
            store.expire(now + NORMAL_TIMEOUT),
            [closed(gone, Reason::Expired)]
        );
        assert_eq!(summaries(&store), ["quiet"]);
    }

    #[test]
    fn the_default_timeout_follows_the_urgency() {
        let now = Instant::now();
        for (urgency, deadline) in [
            (Urgency::Low, Some(now + Duration::from_secs(5))),
            (Urgency::Normal, Some(now + Duration::from_secs(10))),
            (Urgency::Critical, None),
        ] {
            let mut store = store();
            let default_expiry = Incoming {
                urgency,
                ..incoming("a")
            };
            notify(&mut store, default_expiry, now);
            assert_eq!(store.next_deadline(), deadline, "{urgency:?}");
        }
    }

    #[test]
    fn a_held_banner_outlives_its_deadline() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        store.set_held(true, now + Duration::from_secs(1));
        assert_eq!(store.next_deadline(), None);
        assert_eq!(store.expire(now + 10 * NORMAL_TIMEOUT), []);
        assert!(get(&store, id).banner);
    }

    #[test]
    fn releasing_gives_back_the_time_left_and_at_least_two_seconds() {
        let mut store = store();
        let start = Instant::now();
        let long = notify(&mut store, incoming("long"), start);
        let mut nearly = incoming("nearly");
        nearly.expiry = Expiry::After(Duration::from_secs(3));
        let nearly = notify(&mut store, nearly, start);

        // 2.5 s in: 7.5 s left of the first, 0.5 s of the second
        let held_at = start + Duration::from_millis(2500);
        store.set_held(true, held_at);
        // one that arrives while held has all its time when released
        let mut late = incoming("late");
        late.expiry = Expiry::After(Duration::from_secs(4));
        let late = notify(&mut store, late, held_at + Duration::from_secs(30));

        let released = held_at + Duration::from_secs(60);
        store.set_held(false, released);
        assert_eq!(
            store.next_deadline(),
            Some(released + Duration::from_secs(2))
        );
        store.expire(released + Duration::from_secs(2));
        assert!(!get(&store, nearly).banner);
        assert!(get(&store, long).banner && get(&store, late).banner);
        store.expire(released + Duration::from_secs(4));
        assert!(!get(&store, late).banner);
        assert!(get(&store, long).banner);
        store.expire(released + Duration::from_millis(7500));
        assert!(!get(&store, long).banner);
    }

    #[test]
    fn a_synchronous_tag_replaces_the_newest_open_notification_with_it() {
        let mut store = store();
        let now = Instant::now();
        let tagged = |summary: &str| Incoming {
            tag: Some("volume".into()),
            ..incoming(summary)
        };
        let first = notify(&mut store, tagged("40%"), now);
        notify(&mut store, incoming("other"), now);
        assert_eq!(notify(&mut store, tagged("50%"), now), first);
        assert_eq!(summaries(&store), ["other", "50%"]);
        assert!(get(&store, first).banner);
        // another tag is another notification
        let untagged_match = Incoming {
            tag: Some("brightness".into()),
            ..incoming("bright")
        };
        assert_ne!(notify(&mut store, untagged_match, now), first);
    }

    #[test]
    fn a_synchronous_tag_replaces_only_within_one_app_and_never_a_closed_one() {
        let mut store = store();
        let now = Instant::now();
        let tagged = |app: &str| Incoming {
            tag: Some("volume".into()),
            app_name: app.into(),
            ..incoming("a")
        };
        let first = notify(&mut store, tagged("app"), now);
        assert_eq!(notify(&mut store, tagged("app"), now), first);
        assert_ne!(notify(&mut store, tagged("other"), now), first);

        // a closed one is history now
        close_all_as_expired(&mut store);
        let fresh = notify(&mut store, tagged("app"), now);
        assert_ne!(fresh, first);
        assert_eq!(open_count(&store), 1);
    }

    #[test]
    fn a_sandboxed_sender_replaces_by_tag_only_through_its_own_connection() {
        let mut store = store();
        let now = Instant::now();
        let tagged = |sender: &str| Incoming {
            tag: Some("volume".into()),
            sender: Some(sender.into()),
            origin: Origin::SandboxedApp,
            ..incoming("a")
        };
        let first = notify(&mut store, tagged(SENDER), now);
        assert_ne!(notify(&mut store, tagged(":1.2"), now), first);
        assert_eq!(notify(&mut store, tagged(SENDER), now), first);
    }

    #[test]
    fn dismissing_removes_and_closes() {
        let mut store = store();
        let now = Instant::now();
        let a = notify(&mut store, incoming("a"), now);
        let b = notify(&mut store, incoming("b"), now);
        assert_eq!(store.dismiss(a, now), [closed(a, Reason::Dismissed)]);
        assert_eq!(store.dismiss(a, now), []);
        assert_eq!(summaries(&store), ["b"]);
        notify(&mut store, incoming("c"), now);
        let c = NotificationId(3);
        assert_eq!(
            store.dismiss_all(now),
            [closed(c, Reason::Dismissed), closed(b, Reason::Dismissed)]
        );
        assert_eq!(store.next_deadline(), None);
    }

    #[test]
    fn close_notification_removes_and_tells_unknown_ids() {
        let mut store = store();
        let now = Instant::now();
        let a = notify(&mut store, incoming("a"), now);
        assert_eq!(
            store.close(a, Some(SENDER), now),
            Some(vec![closed(a, Reason::Closed)])
        );
        assert_eq!(store.close(a, Some(SENDER), now), None);
        // a closed one leaves the history quietly: it was closed already
        let b = notify(&mut store, incoming("b"), now);
        close_all_as_expired(&mut store);
        assert_eq!(store.close(b, Some(SENDER), now), Some(Vec::new()));
        assert_eq!(summaries(&store), Vec::<String>::new());
    }

    #[test]
    fn invoking_an_action_closes_the_notification_with_the_token_first() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        assert_eq!(store.invoke(id, "nonexistent", None, now), []);
        assert_eq!(
            store.invoke(id, "default", Some("token".into()), now),
            [
                to_sender(Signal::ActivationToken(id, "token".into())),
                to_sender(Signal::ActionInvoked(id, "default".into())),
                closed(id, Reason::Dismissed)
            ]
        );
        assert_eq!(summaries(&store), Vec::<String>::new());
    }

    #[test]
    fn replying_closes_the_notification() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        let mut no_reply = incoming("b");
        no_reply.reply = None;
        let other = notify(&mut store, no_reply, now);
        assert_eq!(store.reply(other, "hi".into(), now), []);
        assert_eq!(
            store.reply(id, "hi".into(), now),
            [
                to_sender(Signal::Replied(id, "hi".into())),
                closed(id, Reason::Dismissed)
            ]
        );
    }

    #[test]
    fn do_not_disturb_holds_back_banners_but_critical_ones() {
        let mut store = store();
        let now = Instant::now();
        let shown = notify(&mut store, incoming("shown"), now);
        let mut critical = incoming("critical");
        critical.urgency = Urgency::Critical;
        let critical_shown = notify(&mut store, critical, now);

        store.set_do_not_disturb(true, now);
        assert!(!get(&store, shown).banner);
        assert!(get(&store, critical_shown).banner);

        let quiet = notify(&mut store, incoming("quiet"), now);
        let mut critical = incoming("critical too");
        critical.urgency = Urgency::Critical;
        let loud = notify(&mut store, critical, now);
        assert!(!get(&store, quiet).banner);
        assert!(get(&store, loud).banner);
        assert!(store.snapshot(true).do_not_disturb);

        // held back, they stay open
        assert_eq!(store.expire(now + NORMAL_TIMEOUT), []);
        assert_eq!(open_count(&store), 4);
        store.set_do_not_disturb(false, now);
        assert!(!get(&store, quiet).banner);
    }

    #[test]
    fn marking_seen_ends_every_banner_but_closes_nothing() {
        let mut store = store();
        let now = Instant::now();
        let shown = notify(&mut store, incoming("shown"), now);
        let mut critical = incoming("critical");
        critical.urgency = Urgency::Critical;
        let critical_shown = notify(&mut store, critical, now);

        store.mark_seen(now);
        assert!(!get(&store, shown).banner);
        assert!(!get(&store, critical_shown).banner);
        assert_eq!(store.expire(now), []);
        assert_eq!(store.next_deadline(), None);

        // one that arrives afterwards pops up
        let later = notify(&mut store, incoming("later"), now);
        assert!(get(&store, later).banner);
        assert_eq!(store.expire(now + NORMAL_TIMEOUT), []);
        assert!(!get(&store, later).banner);
        assert_eq!(open_count(&store), 3);
    }

    #[test]
    fn the_settings_keep_the_next_id_and_dnd_but_no_notifications() {
        let mut store = store();
        let now = Instant::now();
        notify(&mut store, incoming("a"), now);
        store.set_do_not_disturb(true, now);

        let mut restored = Store::from_settings(&store.to_settings());
        assert_eq!(summaries(&restored), Vec::<String>::new());
        assert!(restored.snapshot(true).do_not_disturb);
        assert_eq!(restored.next_deadline(), None);
        assert_eq!(
            notify(&mut restored, incoming("next"), now),
            NotificationId(1 + ID_BLOCK)
        );
    }

    #[test]
    fn ids_are_reserved_in_blocks_that_are_saved_before_they_are_used() {
        let mut store = store();
        let now = Instant::now();
        assert!(
            store.take_reservation(),
            "the first block is saved at the start"
        );
        assert!(!store.take_reservation());
        assert_eq!(store.to_settings().next_id, 1 + ID_BLOCK);
        for _ in 1..ID_BLOCK {
            notify(&mut store, incoming("a"), now);
        }
        assert!(!store.take_reservation(), "the block still has its last id");
        assert_eq!(store.to_settings().next_id, 1 + ID_BLOCK);
        notify(&mut store, incoming("last"), now);
        assert!(store.take_reservation());
        let saved = store.to_settings().next_id;
        assert_eq!(saved, 1 + 2 * ID_BLOCK);
        // a restart from the saved settings hands out ids above every id given
        let mut restarted = Store::from_settings(&store.to_settings());
        assert!(notify(&mut restarted, incoming("b"), now).0 > ID_BLOCK);
    }

    #[test]
    fn a_reservation_wraps_around_skipping_0() {
        assert_eq!(after(u32::MAX - 1, 1), u32::MAX);
        assert_eq!(after(u32::MAX, 1), 1);
        assert_eq!(after(u32::MAX - 10, 1024), 1014);
        let store = Store::from_settings(&SettingsFile {
            next_id: u32::MAX,
            ..SettingsFile::default()
        });
        assert_eq!(store.to_settings().next_id, ID_BLOCK);
    }

    #[test]
    fn signals_go_to_the_sender_and_a_shell_notification_tells_nobody() {
        let mut store = store();
        let now = Instant::now();
        let mut other = incoming("other");
        other.sender = Some(":1.2".into());
        let mine = notify(&mut store, incoming("mine"), now);
        let theirs = notify(&mut store, other, now);
        let own = notify(
            &mut store,
            Incoming::own("own".into(), String::new(), "", Urgency::Normal),
            now,
        );
        let to = |signals: Vec<Outgoing>| signals.into_iter().map(|out| out.to).collect::<Vec<_>>();
        assert_eq!(
            to(store.reply(theirs, "secret".into(), now)),
            [":1.2", ":1.2"]
        );
        assert_eq!(to(store.dismiss(mine, now)), [":1.1"]);
        assert_eq!(store.dismiss(own, now), []);
    }

    #[test]
    fn another_connection_replaces_by_app_name_and_only_the_sender_closes() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("mine"), now);

        let mut other_app = incoming("other app");
        other_app.app_name = "other".into();
        other_app.sender = Some(":1.2".into());
        other_app.replaces = Some(id);
        assert_ne!(
            notify(&mut store, other_app, now),
            id,
            "another app gets a new id"
        );
        assert_eq!(summaries(&store), ["other app", "mine"]);
        assert_eq!(store.close(id, Some(":1.2"), now), None);
        assert_eq!(store.close(id, None, now), None);

        let mut same_app = incoming("replaced");
        same_app.sender = Some(":1.3".into());
        same_app.replaces = Some(id);
        assert_eq!(
            notify(&mut store, same_app, now),
            id,
            "the same app name replaces"
        );
        assert_eq!(summaries(&store), ["other app", "replaced"]);
        assert_eq!(
            store.close(id, Some(":1.1"), now),
            None,
            "the old connection no longer owns it"
        );
        assert_eq!(
            store.close(id, Some(":1.3"), now).map(|out| out.len()),
            Some(1)
        );
    }

    #[test]
    fn a_shell_notification_can_be_neither_replaced_nor_closed_from_the_bus() {
        let mut store = store();
        let now = Instant::now();
        let own = notify(
            &mut store,
            Incoming::own("own".into(), String::new(), "", Urgency::Critical),
            now,
        );
        assert_eq!(store.close(own, Some(":1.1"), now), None);
        let mut hijack = incoming("hijack");
        hijack.app_name = "atria".into();
        hijack.replaces = Some(own);
        assert_ne!(notify(&mut store, hijack, now), own);
    }

    #[test]
    fn a_sandboxed_sender_replaces_only_through_its_own_connection() {
        let mut store = store();
        let now = Instant::now();
        let id = notify(&mut store, incoming("victim"), now);

        let mut stranger = incoming("claims the name");
        stranger.sender = Some(":1.2".into());
        stranger.replaces = Some(id);
        stranger.origin = Origin::SandboxedApp;
        assert_ne!(
            notify(&mut store, stranger, now),
            id,
            "the app name of another connection isn't enough"
        );
        assert_eq!(summaries(&store), ["claims the name", "victim"]);

        let mut same_connection = incoming("updated");
        same_connection.replaces = Some(id);
        same_connection.origin = Origin::SandboxedApp;
        assert_eq!(notify(&mut store, same_connection, now), id);
        assert_eq!(summaries(&store), ["claims the name", "updated"]);
    }

    #[test]
    fn only_the_shell_posts_an_own_notification() {
        let mut store = store();
        let now = Instant::now();
        let own = notify(
            &mut store,
            Incoming::own("own".into(), String::new(), "", Urgency::Normal),
            now,
        );
        let mut impostor = incoming("impostor");
        impostor.app_name = "atria".into();
        let impostor = notify(&mut store, impostor, now);
        assert!(get(&store, own).own);
        assert!(!get(&store, impostor).own);
    }

    fn from_sender(summary: &str, sender: &str, urgency: Urgency) -> Incoming {
        Incoming {
            sender: Some(sender.into()),
            urgency,
            expiry: Expiry::Never,
            ..incoming(summary)
        }
    }

    fn open_count(store: &Store) -> usize {
        store.entries.iter().filter(|entry| entry.open).count()
    }

    #[test]
    fn a_sender_keeps_at_most_its_share_open_the_oldest_non_critical_closing_first() {
        let mut store = store();
        let now = Instant::now();
        let critical = notify(
            &mut store,
            from_sender("critical", ":1.5", Urgency::Critical),
            now,
        );
        let oldest = notify(
            &mut store,
            from_sender("oldest", ":1.5", Urgency::Normal),
            now,
        );
        let mut signals = Vec::new();
        // the critical one and the oldest are open already: one over the cap
        for index in 0..MAX_OPEN_PER_SENDER - 1 {
            notify(
                &mut store,
                from_sender(&format!("n{index}"), ":1.5", Urgency::Normal),
                now,
            );
            signals.extend(store.trim_open(Some(":1.5"), now));
        }
        assert_eq!(
            signals,
            [Outgoing {
                to: ":1.5".into(),
                signal: Signal::Closed(oldest, Reason::Expired)
            }]
        );
        assert_eq!(open_count(&store), MAX_OPEN_PER_SENDER);
        assert!(
            get(&store, critical).urgency == Urgency::Critical
                && store
                    .entries
                    .iter()
                    .any(|entry| entry.open && entry.notification.id == critical)
        );
        // the closed one is history, without its actions
        assert_eq!(get(&store, oldest).actions, []);
    }

    #[test]
    fn one_sender_flooding_critical_notifications_only_costs_itself() {
        let mut store = store();
        let now = Instant::now();
        let other = notify(
            &mut store,
            from_sender("other", ":1.6", Urgency::Normal),
            now,
        );
        for index in 0..(3 * MAX_OPEN_PER_SENDER) {
            notify(
                &mut store,
                from_sender(&format!("c{index}"), ":1.5", Urgency::Critical),
                now,
            );
            store.trim_open(Some(":1.5"), now);
        }
        assert_eq!(open_count(&store), MAX_OPEN_PER_SENDER + 1);
        assert!(
            store
                .entries
                .iter()
                .any(|entry| entry.open && entry.notification.id == other)
        );
    }

    #[test]
    fn all_senders_together_keep_at_most_the_total_open() {
        let mut store = store();
        let now = Instant::now();
        for index in 0..(2 * MAX_OPEN) {
            let sender = format!(":1.{}", 10 + index / MAX_OPEN_PER_SENDER);
            notify(
                &mut store,
                from_sender(&format!("n{index}"), &sender, Urgency::Normal),
                now,
            );
            store.trim_open(Some(&sender), now);
        }
        assert_eq!(open_count(&store), MAX_OPEN);
        // the history of what closed is bounded as before
        assert!(store.entries.len() <= MAX_OPEN + HISTORY);
    }

    const LINGER: Duration = Duration::from_millis(300);

    fn lingering(store: &mut Store) {
        store.set_linger(LINGER);
    }

    /// The banner list as (id, banner, leaving), in its order.
    fn banner_rows(store: &Store) -> Vec<(u32, bool, bool)> {
        store
            .snapshot(true)
            .banners
            .iter()
            .map(|row| (row.id.0, row.banner, row.leaving))
            .collect()
    }

    fn history_ids(store: &Store) -> Vec<u32> {
        store
            .snapshot(true)
            .notifications
            .iter()
            .map(|row| row.id.0)
            .collect()
    }

    #[test]
    fn an_expired_banner_lingers_in_its_place_and_stays_in_the_history() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let first = notify(&mut store, incoming("first"), now);
        let later = now + Duration::from_secs(1);
        let second = notify(&mut store, incoming("second"), later);
        let due = now + NORMAL_TIMEOUT;
        store.expire(due);
        assert_eq!(
            banner_rows(&store),
            [(second.0, true, false), (first.0, false, true)]
        );
        assert_eq!(history_ids(&store), [second.0, first.0]);
        assert!(
            store
                .snapshot(true)
                .notifications
                .iter()
                .all(|row| !row.leaving),
            "the history never leaves"
        );
        assert_eq!(store.next_deadline(), Some(due + LINGER));
        store.expire(due + LINGER);
        assert_eq!(banner_rows(&store), [(second.0, true, false)]);
        assert_eq!(history_ids(&store), [second.0, first.0]);
    }

    #[test]
    fn without_a_linger_a_banner_goes_at_once() {
        let mut store = store();
        let now = Instant::now();
        let kept = notify(&mut store, incoming("kept"), now);
        let dismissed = notify(&mut store, incoming("dismissed"), now);
        store.expire(now + NORMAL_TIMEOUT);
        assert_eq!(banner_rows(&store), []);
        let again = notify(&mut store, incoming("again"), now);
        store.dismiss(again, now);
        assert_eq!(banner_rows(&store), []);
        assert_eq!(history_ids(&store), [dismissed.0, kept.0]);
        assert_eq!(store.next_deadline(), None);
    }

    #[test]
    fn a_dismissed_banner_leaves_the_history_at_once_and_lingers() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let first = notify(&mut store, incoming("first"), now);
        let second = notify(&mut store, incoming("second"), now);
        let third = notify(&mut store, incoming("third"), now);
        assert_eq!(
            store.dismiss(second, now),
            [closed(second, Reason::Dismissed)],
            "the application hears it at once"
        );
        assert_eq!(history_ids(&store), [third.0, first.0]);
        assert_eq!(
            banner_rows(&store),
            [
                (third.0, true, false),
                (second.0, false, true),
                (first.0, true, false)
            ]
        );
        assert_eq!(
            store.dismiss(second, now),
            [],
            "a lingering row can't be dismissed again"
        );
        assert!(store.close(second, Some(SENDER), now).is_none());
        store.expire(now + LINGER);
        assert_eq!(
            banner_rows(&store),
            [(third.0, true, false), (first.0, true, false)]
        );
        assert_eq!(store.next_deadline(), Some(now + NORMAL_TIMEOUT));
    }

    #[test]
    fn a_banner_its_sender_closes_lingers() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        assert_eq!(
            store.close(id, Some(SENDER), now),
            Some(vec![closed(id, Reason::Closed)])
        );
        assert_eq!(history_ids(&store), Vec::<u32>::new());
        assert_eq!(banner_rows(&store), [(id.0, false, true)]);
        store.expire(now + LINGER);
        assert_eq!(banner_rows(&store), []);
        assert!(store.entries.is_empty());
    }

    #[test]
    fn dismissing_all_or_a_group_lingers_the_banners_among_them() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let a = notify(&mut store, incoming("a"), now);
        let b = notify(&mut store, incoming("b"), now);
        store.dismiss_group(a, now);
        assert_eq!(banner_rows(&store).len(), 2);
        assert_eq!(history_ids(&store), Vec::<u32>::new());
        let c = notify(&mut store, incoming("c"), now);
        store.dismiss_all(now);
        assert_eq!(
            banner_rows(&store),
            [(c.0, false, true), (b.0, false, true), (a.0, false, true)]
        );
        store.expire(now + LINGER);
        assert!(store.entries.is_empty());
    }

    #[test]
    fn a_hold_keeps_current_banners_but_not_leaving_rows() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let leaving = notify(&mut store, incoming("leaving"), now);
        let held = notify(&mut store, incoming("held"), now);
        store.dismiss(leaving, now);
        store.set_held(true, now);
        store.expire(now + NORMAL_TIMEOUT * 2);
        assert_eq!(banner_rows(&store), [(held.0, true, false)]);
        store.set_held(false, now + NORMAL_TIMEOUT * 2);
        assert_eq!(store.next_deadline(), Some(now + NORMAL_TIMEOUT * 3));
    }

    #[test]
    fn a_hold_doesnt_stop_a_leaving_row_from_going() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        store.dismiss(id, now);
        store.set_held(true, now);
        assert_eq!(store.next_deadline(), Some(now + LINGER));
        store.expire(now + LINGER);
        assert_eq!(banner_rows(&store), []);
    }

    #[test]
    fn a_replacement_doesnt_leave_and_brings_a_leaving_row_back() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let current = notify(&mut store, incoming("one"), now);
        let expired = notify(&mut store, incoming("two"), now);
        store.expire(now + NORMAL_TIMEOUT);
        assert_eq!(
            banner_rows(&store),
            [(expired.0, false, true), (current.0, false, true)]
        );
        let again = now + NORMAL_TIMEOUT + Duration::from_millis(100);
        let mut replacement = incoming("two again");
        replacement.replaces = Some(expired);
        assert_eq!(notify(&mut store, replacement, again), expired);
        assert_eq!(
            banner_rows(&store),
            [(expired.0, true, false), (current.0, false, true)],
            "current again, in its place"
        );
        store.expire(now + NORMAL_TIMEOUT + LINGER);
        assert_eq!(banner_rows(&store), [(expired.0, true, false)]);

        let mut replacement = incoming("three");
        replacement.replaces = Some(expired);
        notify(&mut store, replacement, again);
        assert_eq!(
            banner_rows(&store),
            [(expired.0, true, false)],
            "no row of its own"
        );
    }

    #[test]
    fn marking_seen_and_do_not_disturb_linger_the_banners_they_end() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let seen = notify(&mut store, incoming("seen"), now);
        store.mark_seen(now);
        assert_eq!(banner_rows(&store), [(seen.0, false, true)]);
        store.expire(now + LINGER);
        let quiet = notify(&mut store, incoming("quiet"), now);
        store.set_do_not_disturb(true, now);
        assert_eq!(banner_rows(&store), [(quiet.0, false, true)]);
        assert_eq!(history_ids(&store), [quiet.0, seen.0]);
    }

    #[test]
    fn a_transient_notification_that_closes_lingers_as_a_row_only() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let mut transient = incoming("transient");
        transient.transient = true;
        let id = notify(&mut store, transient, now);
        store.expire(now + NORMAL_TIMEOUT);
        assert_eq!(history_ids(&store), Vec::<u32>::new());
        assert_eq!(banner_rows(&store), [(id.0, false, true)]);
        store.expire(now + NORMAL_TIMEOUT + LINGER);
        assert!(store.entries.is_empty());
    }

    #[test]
    fn a_leaving_row_keeps_its_id_from_a_new_notification() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        store.dismiss(id, now);
        store.next_id = id.0;
        let fresh = notify(&mut store, incoming("b"), now);
        assert_ne!(fresh, id);
        assert_eq!(banner_rows(&store).len(), 2);
    }

    #[test]
    fn the_linger_change_leaves_the_running_rows_alone() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        let id = notify(&mut store, incoming("a"), now);
        store.dismiss(id, now);
        store.set_linger(Duration::ZERO);
        assert_eq!(store.next_deadline(), Some(now + LINGER));
    }
    fn rules(low: u64, normal: u64, max: usize) -> BannerRules {
        BannerRules {
            low: Duration::from_secs(low),
            normal: Duration::from_secs(normal),
            max,
        }
    }

    fn showing(store: &Store) -> Vec<u32> {
        store
            .snapshot(true)
            .banners
            .iter()
            .filter(|row| row.banner)
            .map(|row| row.id.0)
            .collect()
    }

    #[test]
    fn configured_timeouts_apply_to_the_default_only() {
        let now = Instant::now();
        for (urgency, expiry, deadline) in [
            (Urgency::Low, Expiry::Default, Some(2)),
            (Urgency::Normal, Expiry::Default, Some(3)),
            (
                Urgency::Normal,
                Expiry::After(Duration::from_secs(7)),
                Some(7),
            ),
            (Urgency::Normal, Expiry::Never, None),
            (Urgency::Critical, Expiry::Default, None),
        ] {
            let mut store = store();
            store.set_rules(rules(2, 3, 0), now);
            let incoming = Incoming {
                urgency,
                expiry,
                ..incoming("a")
            };
            notify(&mut store, incoming, now);
            assert_eq!(
                store.next_deadline(),
                deadline.map(|seconds| now + Duration::from_secs(seconds)),
                "{urgency:?}"
            );
        }
    }

    #[test]
    fn without_a_limit_every_banner_shows() {
        let mut store = store();
        let now = Instant::now();
        let ids: Vec<u32> = (0..5)
            .map(|index| notify(&mut store, incoming(&format!("{index}")), now).0)
            .collect();
        let mut shown = showing(&store);
        shown.sort_unstable();
        assert_eq!(shown, ids);
    }

    #[test]
    fn a_banner_over_the_limit_waits_and_shows_in_arrival_order_with_its_full_timeout() {
        let mut store = store();
        store.set_rules(rules(5, 10, 1), Instant::now());
        let now = Instant::now();
        let first = notify(&mut store, incoming("first"), now);
        let second = notify(&mut store, incoming("second"), now);
        let third = notify(&mut store, incoming("third"), now);
        assert_eq!(showing(&store), [first.0]);
        // a waiting banner is open and in the history, but its timer isn't running
        assert!(!get(&store, second).banner);
        assert_eq!(store.next_deadline(), Some(now + NORMAL_TIMEOUT));

        let at = now + NORMAL_TIMEOUT;
        store.expire(at);
        assert_eq!(showing(&store), [second.0]);
        assert_eq!(store.next_deadline(), Some(at + NORMAL_TIMEOUT));
        store.expire(at + NORMAL_TIMEOUT);
        assert_eq!(showing(&store), [third.0]);
        assert_eq!(store.next_deadline(), Some(at + 2 * NORMAL_TIMEOUT));
    }

    #[test]
    fn a_dismissed_banner_gives_its_slot_to_the_oldest_waiting_one() {
        let mut store = store();
        store.set_rules(rules(5, 10, 2), Instant::now());
        let now = Instant::now();
        let ids: Vec<_> = (0..4)
            .map(|index| notify(&mut store, incoming(&format!("{index}")), now))
            .collect();
        assert_eq!(showing(&store), [ids[1].0, ids[0].0]);
        store.dismiss(ids[0], now);
        assert_eq!(showing(&store), [ids[2].0, ids[1].0]);
        // one that never showed is dismissed without a trace
        store.dismiss(ids[3], now);
        assert_eq!(banner_rows(&store).len(), 2);
    }

    #[test]
    fn a_waiting_banner_is_not_held_and_shows_held_with_its_whole_time() {
        let mut store = store();
        let now = Instant::now();
        store.set_rules(rules(5, 10, 1), now);
        let first = notify(&mut store, incoming("first"), now);
        let second = notify(&mut store, incoming("second"), now);
        // a hold and its release give the waiting one nothing
        store.set_held(true, now);
        store.set_held(false, now + Duration::from_secs(1));
        assert!(!get(&store, second).banner);
        assert_eq!(
            store.next_deadline(),
            Some(now + Duration::from_secs(1) + NORMAL_TIMEOUT)
        );
        // it shows while held: no deadline runs, and after the release it has all its time
        store.set_held(true, now + Duration::from_secs(2));
        store.dismiss(first, now + Duration::from_secs(2));
        assert_eq!(showing(&store), [second.0]);
        assert_eq!(store.next_deadline(), None);
        let release = now + Duration::from_secs(60);
        store.set_held(false, release);
        assert_eq!(store.next_deadline(), Some(release + NORMAL_TIMEOUT));
    }

    #[test]
    fn do_not_disturb_ends_the_waiting_banners_too() {
        let mut store = store();
        let now = Instant::now();
        store.set_rules(rules(5, 10, 1), now);
        let first = notify(&mut store, incoming("first"), now);
        let critical = notify(
            &mut store,
            Incoming {
                urgency: Urgency::Critical,
                ..incoming("critical")
            },
            now,
        );
        notify(&mut store, incoming("later"), now);
        store.set_do_not_disturb(true, now);
        // the critical one is next in line; the others never show
        assert_eq!(showing(&store), [critical.0]);
        store.dismiss(critical, now);
        assert_eq!(showing(&store), Vec::<u32>::new());
        assert!(!get(&store, first).banner);
    }

    #[test]
    fn a_leaving_banner_frees_its_slot_while_it_lingers() {
        let mut store = store();
        lingering(&mut store);
        let now = Instant::now();
        store.set_rules(rules(5, 10, 1), now);
        let first = notify(&mut store, incoming("first"), now);
        let second = notify(&mut store, incoming("second"), now);
        store.dismiss(first, now);
        assert_eq!(
            banner_rows(&store),
            [(second.0, true, false), (first.0, false, true)]
        );
    }

    #[test]
    fn raising_the_limit_shows_the_waiting_ones_and_lowering_keeps_the_showing_ones() {
        let mut store = store();
        let now = Instant::now();
        store.set_rules(rules(5, 10, 1), now);
        let ids: Vec<_> = (0..3)
            .map(|index| notify(&mut store, incoming(&format!("{index}")), now))
            .collect();
        store.set_rules(rules(5, 10, 0), now);
        assert_eq!(showing(&store).len(), 3);
        store.set_rules(rules(5, 10, 1), now);
        assert_eq!(showing(&store).len(), 3);
        assert!(ids.iter().all(|id| get(&store, *id).banner));
    }

    #[test]
    fn a_replacement_of_a_showing_banner_keeps_its_slot() {
        let mut store = store();
        let now = Instant::now();
        store.set_rules(rules(5, 10, 1), now);
        let first = notify(&mut store, incoming("first"), now);
        let waiting = notify(&mut store, incoming("waiting"), now);
        let replacement = Incoming {
            replaces: Some(first),
            ..incoming("replacement")
        };
        assert_eq!(notify(&mut store, replacement, now), first);
        assert_eq!(showing(&store), [first.0]);
        assert!(!get(&store, waiting).banner);
    }

    #[test]
    fn a_notification_withheld_by_do_not_disturb_never_waits_for_a_slot() {
        let mut store = store();
        let now = Instant::now();
        store.set_rules(rules(5, 10, 1), now);
        store.set_do_not_disturb(true, now);
        let critical = notify(
            &mut store,
            Incoming {
                urgency: Urgency::Critical,
                ..incoming("critical")
            },
            now,
        );
        let withheld = notify(&mut store, incoming("withheld"), now);
        store.dismiss(critical, now);
        assert_eq!(showing(&store), Vec::<u32>::new());
        assert!(!get(&store, withheld).banner);
    }
}
