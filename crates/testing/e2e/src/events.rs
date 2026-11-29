//! The shell's test events: facts inside the shell (a drag's state, a window shown, a demand that
//! changed) that a test waits on instead of counting log text. The shell records them in test
//! mode; `atria msg test-events` reads them. Names and fields are listed in docs/testing.md.
//!
//! ```ignore
//! let mark = shell.events().mark();
//! shell.pointer().move_to(40, 40);
//! let entered = mark.wait_for("drag_in_entered");
//! let done = entered.mark().wait_for("drag_in_read_done");
//! ```

//! # The events
//!
//! Names are snake case and stable; a test depends on them. A callsite sits beside the log line
//! it replaces or in its own right: `tracing::info!(target: "atria_test", event = "name", …)`.
//!
//! - Window: `shown`, `hidden` (window, step), `hide_deferred` (window), `first_frame_after_show`
//!   (window), `frame_committed` (window, width, height: the physical size drawn), `window_counted`
//!   (global, reads: what a window counts of a global, comma-joined).
//! - Drag in: `drag_in_entered` (generation, text, files, reads), `drag_in_read_started`
//!   (generation, kind), `drag_in_read_done` (generation, kind, length), `drag_in_read_gave_up`
//!   (generation, kind, reason), `drag_in_read_cancelled` (generation), `drag_in_payload`
//!   (generation, text, files), `drag_in_left` (generation), `drag_in_dropped` (action).
//! - Drag out: `drag_out_requested`, `drag_out_refused` (reason), `drag_out_created` (via),
//!   `drag_out_taken`, `drag_out_action_chosen` (action), `drag_out_dropped`, `drag_out_ended`
//!   (how), `drag_out_timed_out`; `too_many_readers`.
//! - Services: `service_available` (service), `service_unavailable` (service, reason),
//!   `demand_changed` (service, reads), `hold_started` and `hold_ended` (held, services),
//!   `hold_timed_out` (reason `delivery` or `quiet`, services), `script_started` and
//!   `script_stopped` (global).

use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_ipc::{Request, Response, TestEvent, TestEvents};
use serde_json::{Map, Value};

use crate::shell::Log;
use crate::{POLL, pause, request, retry, timeout};

/// The fields of an event next to its name.
pub type Fields = Map<String, Value>;

/// One event the shell recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// Its number, counting up from 1 in the shell.
    pub seq: u64,
    /// What happened, in snake case.
    pub name: String,
    /// The typed fields.
    pub fields: Fields,
}

impl Event {
    fn of(event: TestEvent) -> Self {
        Self {
            seq: event.seq,
            name: event.event,
            fields: event.fields,
        }
    }

    /// A text field.
    #[must_use]
    pub fn text(&self, field: &str) -> Option<&str> {
        self.fields.get(field)?.as_str()
    }

    /// A number field.
    #[must_use]
    pub fn number(&self, field: &str) -> Option<u64> {
        self.fields.get(field)?.as_u64()
    }

    /// A true-or-false field.
    #[must_use]
    pub fn flag(&self, field: &str) -> Option<bool> {
        self.fields.get(field)?.as_bool()
    }

    /// The point right after this event, to wait for what follows it.
    #[must_use]
    pub fn mark(&self) -> Mark {
        Mark {
            after: self.seq,
            log: None,
        }
    }

    fn line(&self) -> String {
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        format!("#{} {} {}", self.seq, self.name, fields.join(" "))
            .trim_end()
            .to_owned()
    }
}

/// The events of the shell of this session, from its start.
#[derive(Debug, Clone)]
pub struct Events {
    log: Arc<Log>,
}

/// A point in the shell's events: what a wait looks after.
#[derive(Debug, Clone)]
pub struct Mark {
    after: u64,
    log: Option<Arc<Log>>,
}

impl Events {
    pub(crate) fn new(log: Arc<Log>) -> Self {
        Self { log }
    }

    /// The latest event now: waits on this mark see only what happens after.
    pub fn mark(&self) -> Mark {
        let last = fetch(u64::MAX)
            .unwrap_or_else(|error| panic!("test events: {error}"))
            .last;
        Mark {
            after: last,
            log: Some(Arc::clone(&self.log)),
        }
    }

    fn start(&self) -> Mark {
        Mark {
            after: 0,
            log: Some(Arc::clone(&self.log)),
        }
    }

    /// Waits for the first event `name` of the shell's life.
    pub fn wait_for(&self, name: &str) -> Event {
        self.start().wait_for(name)
    }

    /// Waits for the first event `name` whose fields `matches`.
    pub fn wait_for_with(&self, name: &str, matches: impl Fn(&Fields) -> bool) -> Event {
        self.start().wait_for_with(name, matches)
    }

    /// How many events `name` the shell recorded so far, in all.
    pub fn count(&self, name: &str) -> usize {
        let seen = fetch(u64::MAX).unwrap_or_else(|error| panic!("test events: {error}"));
        seen.counts
            .get(name)
            .map_or(0, |count| usize::try_from(*count).unwrap_or(usize::MAX))
    }

    /// How many events `name` whose fields `matches` the shell recorded so far; fails the test
    /// when the ring dropped some, which the total can't say about.
    pub fn count_with(&self, name: &str, matches: impl Fn(&Fields) -> bool) -> usize {
        self.start().count_with(name, matches)
    }
}

/// Every event recorded so far, for evidence.
pub(crate) fn all() -> Vec<String> {
    match fetch(0) {
        Ok(events) => lines(&events),
        Err(error) => vec![format!("no events: {error}")],
    }
}

impl Mark {
    /// Waits (as `expect` does) for an event `name` after this mark and returns it.
    pub fn wait_for(&self, name: &str) -> Event {
        self.wait_for_with(name, |_| true)
    }

    /// Waits for an event `name` after this mark whose fields `matches`.
    pub fn wait_for_with(&self, name: &str, matches: impl Fn(&Fields) -> bool) -> Event {
        let outcome = wait_in(&mut fetch, self.after, name, &matches, timeout());
        match outcome {
            Ok(event) => {
                self.record(format!("event {name}: ok"));
                event
            }
            Err(message) => {
                self.record(&message);
                panic!("{message}")
            }
        }
    }

    /// How many events `name` came after this mark.
    pub fn count(&self, name: &str) -> usize {
        self.count_with(name, |_| true)
    }

    /// How many events `name` whose fields `matches` came after this mark. Fails the test when
    /// the shell's ring dropped events since: [`Events::count`] counts without that limit.
    pub fn count_with(&self, name: &str, matches: impl Fn(&Fields) -> bool) -> usize {
        let seen = fetch(self.after).unwrap_or_else(|error| panic!("test events: {error}"));
        assert_eq!(
            seen.lost, 0,
            "the shell's ring dropped events: count in all"
        );
        seen.events
            .iter()
            .filter(|event| event.event == name && matches(&event.fields))
            .count()
    }

    /// Fails the test when an event `name` comes after this mark within `within`: for what must
    /// not happen. Looks at least once, after the whole time.
    pub fn none_within(&self, name: &str, within: Duration) {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            pause(POLL);
        }
        let seen = fetch(self.after).unwrap_or_else(|error| panic!("test events: {error}"));
        if seen.events.iter().any(|event| event.event == name) {
            let message = format!(
                "expected no event {name} within {within:?}; seen:\n{}",
                lines(&seen).join("\n")
            );
            self.record(&message);
            panic!("{message}");
        }
        self.record(format!("no event {name} within {within:?}: ok"));
    }

    fn record(&self, what: impl std::fmt::Display) {
        if let Some(log) = &self.log {
            log.record(what);
        }
    }
}

/// Polls `fetch` for an event `name` after `after` that `matches`; the failure names what was
/// waited for and lists what was seen.
fn wait_in(
    fetch: &mut dyn FnMut(u64) -> Result<TestEvents, String>,
    after: u64,
    name: &str,
    matches: &dyn Fn(&Fields) -> bool,
    timeout: Duration,
) -> Result<Event, String> {
    retry(timeout, || {
        let seen = fetch(after)?;
        let found = seen
            .events
            .iter()
            .find(|event| event.event == name && matches(&event.fields));
        match found {
            Some(event) => Ok(Event::of(event.clone())),
            None => Err(lines(&seen).join("\n")),
        }
    })
    .map_err(|seen| {
        format!(
            "expected an event {name} after #{after}, not within {timeout:?}; events seen:\n{}",
            if seen.is_empty() { "none" } else { &seen }
        )
    })
}

/// The events after `after`, from the shell.
fn fetch(after: u64) -> Result<TestEvents, String> {
    match request(&Request::TestEvents { after })? {
        Response::Ok {
            value: Some(value), ..
        } => serde_json::from_str(&value).map_err(|error| format!("unreadable events: {error}")),
        other => Err(format!("unexpected answer to test-events: {other:?}")),
    }
}

fn lines(seen: &TestEvents) -> Vec<String> {
    let lost = (seen.lost > 0).then(|| format!("({} events lost)", seen.lost));
    lost.into_iter()
        .chain(
            seen.events
                .iter()
                .cloned()
                .map(|event| Event::of(event).line()),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, name: &str, fields: Fields) -> TestEvent {
        TestEvent {
            seq,
            event: name.to_owned(),
            fields,
        }
    }

    fn answer(events: Vec<TestEvent>) -> TestEvents {
        TestEvents {
            last: events.last().map_or(0, |event| event.seq),
            lost: 0,
            counts: std::collections::BTreeMap::new(),
            events,
        }
    }

    #[test]
    fn a_wait_returns_the_first_match_with_its_fields() {
        let mut fields = Fields::new();
        fields.insert("files".into(), Value::from(2));
        let seen = answer(vec![
            event(1, "drag_in_entered", Fields::new()),
            event(2, "drag_in_entered", fields),
        ]);
        let found = wait_in(
            &mut |_| Ok(seen.clone()),
            0,
            "drag_in_entered",
            &|fields| fields.get("files") == Some(&Value::from(2)),
            Duration::from_millis(50),
        )
        .unwrap();
        assert_eq!((found.seq, found.number("files")), (2, Some(2)));
        assert_eq!(found.mark().after, 2);
    }

    #[test]
    fn a_timeout_names_the_wait_and_lists_the_events_seen() {
        let mut fields = Fields::new();
        fields.insert("kind".into(), Value::from("Text"));
        let seen = answer(vec![event(4, "drag_in_read_started", fields)]);
        let failure = wait_in(
            &mut |_| Ok(seen.clone()),
            3,
            "drag_in_read_done",
            &|_| true,
            Duration::from_millis(30),
        )
        .unwrap_err();
        assert!(failure.contains("drag_in_read_done after #3"), "{failure}");
        assert!(
            failure.contains("#4 drag_in_read_started kind=\"Text\""),
            "{failure}"
        );
    }

    #[test]
    fn a_timeout_without_events_says_none() {
        let failure = wait_in(
            &mut |_| Ok(answer(vec![])),
            0,
            "shown",
            &|_| true,
            Duration::from_millis(30),
        )
        .unwrap_err();
        assert!(failure.ends_with("none"), "{failure}");
    }
}
