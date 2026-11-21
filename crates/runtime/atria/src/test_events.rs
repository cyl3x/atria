//! Test events: `tracing` events with the target [`TARGET`] and a field `event` naming them, kept
//! in a bounded ring in test mode (`ATRIA_TEST_MODE=1`) for `atria msg test-events`. Without test
//! mode no layer exists, so the callsites stay disabled: `RUST_LOG` neither shows nor hides them.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock, PoisonError};

use atria_ipc::{ErrorCode, Refusal, TestEvent, TestEvents};
use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Metadata, Subscriber};
use tracing_subscriber::filter::{FilterFn, Filtered, filter_fn};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

/// The target of a test event.
pub(crate) const TARGET: &str = "atria_test";

/// How many events the ring keeps; older ones are counted as lost when asked for. A wait looks
/// back a few hundred at most, and a full ring stays well inside the growth a leak test allows.
const CAPACITY: usize = 1024;

/// The ring of the process, made when the layer is installed.
static RING: OnceLock<Ring> = OnceLock::new();

/// The last [`CAPACITY`] events, numbered.
pub(crate) struct Ring {
    inner: Mutex<Inner>,
    capacity: usize,
}

struct Inner {
    events: VecDeque<TestEvent>,
    counts: BTreeMap<String, u64>,
    next: u64,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                events: VecDeque::new(),
                counts: BTreeMap::new(),
                next: 1,
            }),
            capacity,
        }
    }

    fn push(&self, event: String, fields: Map<String, Value>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = inner.next;
        inner.next += 1;
        *inner.counts.entry(event.clone()).or_default() += 1;
        if inner.events.len() >= self.capacity {
            inner.events.pop_front();
        }
        inner.events.push_back(TestEvent { seq, event, fields });
    }

    /// The events after `after`, and how many of them the ring has dropped.
    pub(crate) fn since(&self, after: u64) -> TestEvents {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let first = inner.events.front().map_or(inner.next, |event| event.seq);
        TestEvents {
            last: inner.next - 1,
            lost: first.saturating_sub(after.saturating_add(1)),
            counts: inner.counts.clone(),
            events: inner
                .events
                .iter()
                .filter(|event| event.seq > after)
                .cloned()
                .collect(),
        }
    }
}

/// Records the events of [`TARGET`] into a ring.
pub(crate) struct Recorder(&'static Ring);

/// The fields of one event.
#[derive(Default)]
struct Fields {
    name: Option<String>,
    rest: Map<String, Value>,
}

impl Fields {
    fn put(&mut self, field: &Field, value: Value) {
        match (field.name(), value) {
            ("event", Value::String(name)) => self.name = Some(name),
            ("message", _) => {}
            (name, value) => {
                self.rest.insert(name.to_owned(), value);
            }
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, Value::from(format!("{value:?}")));
    }
}

impl<S: Subscriber> Layer<S> for Recorder {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        if let Some(name) = fields.name {
            self.0.push(name, fields.rest);
        }
    }
}

type Selected<S> = Filtered<Recorder, FilterFn<fn(&Metadata<'_>) -> bool>, S>;

fn is_test_event(metadata: &Metadata<'_>) -> bool {
    metadata.target() == TARGET
}

/// The layer that records into `ring`, filtered on the target alone.
fn layer_for<S>(ring: &'static Ring) -> Selected<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    Recorder(ring).with_filter(filter_fn(is_test_event as fn(&Metadata<'_>) -> bool))
}

/// The layer of the process; call once, only in test mode.
pub(crate) fn layer<S>() -> Selected<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    layer_for(RING.get_or_init(|| Ring::new(CAPACITY)))
}

/// The answer to a `test-events` request: a [`TestEvents`] as JSON.
pub(crate) fn answer(testing: bool, after: u64) -> Result<String, Refusal> {
    if !testing {
        return Err(crate::elements::not_testing());
    }
    let events = RING.get().map(|ring| ring.since(after)).unwrap_or_default();
    serde_json::to_string(&events)
        .map_err(|error| Refusal::new(ErrorCode::Failed, error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::{Registry, layer::SubscriberExt as _};

    fn ring(capacity: usize) -> &'static Ring {
        Box::leak(Box::new(Ring::new(capacity)))
    }

    fn names(events: &TestEvents) -> Vec<&str> {
        events.events.iter().map(|e| e.event.as_str()).collect()
    }

    #[test]
    fn events_come_in_order_after_a_number() {
        let ring = ring(8);
        ring.push("a".into(), Map::new());
        ring.push("b".into(), Map::new());
        ring.push("c".into(), Map::new());
        let all = ring.since(0);
        assert_eq!(names(&all), ["a", "b", "c"]);
        assert_eq!(
            all.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(names(&ring.since(2)), ["c"]);
        assert_eq!(ring.since(3).events.len(), 0);
        assert_eq!(ring.since(0).lost, 0);
    }

    #[test]
    fn the_ring_is_bounded_and_counts_what_it_lost() {
        let ring = ring(3);
        for name in ["a", "b", "c", "d", "e"] {
            ring.push(name.into(), Map::new());
        }
        let all = ring.since(0);
        assert_eq!(names(&all), ["c", "d", "e"]);
        assert_eq!(all.lost, 2);
        // the totals keep what the ring dropped
        assert_eq!(all.counts.get("a"), Some(&1));
        assert_eq!(ring.since(3).lost, 0);
        assert_eq!(ring.since(1).lost, 1);
        assert_eq!(ring.since(5).lost, 0);
    }

    #[test]
    fn the_layer_records_its_target_with_typed_fields_and_nothing_else() {
        let ring = ring(8);
        let subscriber = Registry::default().with(layer_for(ring));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "atria_test", event = "shown", window = "bar", count = 3_u64, ok = true);
            tracing::info!(target: "other", event = "ignored");
            tracing::error!("a log line");
            tracing::trace!(target: "atria_test", event = "quiet");
        });
        let seen = ring.since(0);
        assert_eq!(names(&seen), ["shown", "quiet"]);
        let fields = &seen.events[0].fields;
        assert_eq!(fields["window"], "bar");
        assert_eq!(fields["count"], 3);
        assert_eq!(fields["ok"], true);
    }

    #[test]
    fn the_log_filter_neither_hides_nor_shows_the_events() {
        use tracing_subscriber::{EnvFilter, Layer as _, fmt};
        let ring = ring(8);
        // a log that shows nothing, and one that shows everything but the events' target
        let quiet = fmt::layer()
            .with_writer(std::io::sink)
            .with_filter(EnvFilter::new("off"));
        let subscriber = Registry::default().with(quiet).with(layer_for(ring));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "atria_test", event = "seen");
        });
        assert_eq!(names(&ring.since(0)), ["seen"]);
        let filter = EnvFilter::new("trace").add_directive("atria_test=off".parse().unwrap());
        let loud = fmt::layer().with_writer(std::io::sink).with_filter(filter);
        let ring = self::ring(8);
        let subscriber = Registry::default().with(loud).with(layer_for(ring));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "atria_test", event = "seen");
        });
        assert_eq!(names(&ring.since(0)), ["seen"]);
    }

    #[test]
    fn a_shell_not_in_test_mode_refuses_the_request() {
        let refusal = answer(false, 0).unwrap_err();
        assert_eq!(refusal.code, ErrorCode::TestingOnly);
    }
}
