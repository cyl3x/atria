//! The last warnings and errors the process logged, for `atria report`: a bounded ring that
//! the log subscriber fills with events of those levels, whatever `RUST_LOG` shows. Nothing runs
//! while nothing is logged at them.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::{Filtered, LevelFilter};
use tracing_subscriber::layer::{Context, Layer};

const CAPACITY: usize = 100;
const MAX_LINE: usize = 1024;
const CUT: &str = "…";

static RING: OnceLock<Ring> = OnceLock::new();

pub(crate) struct Ring {
    lines: Mutex<VecDeque<String>>,
    capacity: usize,
    started: Instant,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            lines: Mutex::new(VecDeque::new()),
            capacity,
            started: Instant::now(),
        }
    }

    fn push(&self, mut line: String) {
        cut(&mut line, MAX_LINE);
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() >= self.capacity {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    fn lines(&self) -> Vec<String> {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().cloned().collect()
    }
}

/// Shortens `line` to at most `max` bytes, ending in [`CUT`], at a char boundary.
fn cut(line: &mut String, max: usize) {
    if line.len() <= max {
        return;
    }
    let mut end = max.saturating_sub(CUT.len());
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line.truncate(end);
    line.push_str(CUT);
}

/// The fields of one event as `message key=value ...`, on one line.
#[derive(Default)]
struct Text {
    message: String,
    fields: String,
}

impl Text {
    fn put(&mut self, field: &Field, value: &dyn std::fmt::Display) {
        if field.name() == "message" {
            let _infallible = write!(self.message, "{value}");
        } else {
            let _infallible = write!(self.fields, " {}={value}", field.name());
        }
    }
}

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, &format_args!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, &value);
    }
}

pub(crate) struct Recorder(&'static Ring);

impl<S: Subscriber> Layer<S> for Recorder {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut text = Text::default();
        event.record(&mut text);
        let metadata = event.metadata();
        let level = if *metadata.level() == Level::ERROR {
            "ERROR"
        } else {
            "WARN"
        };
        let line = format!(
            "+{}s {level} {}: {}{}",
            self.0.started.elapsed().as_secs(),
            metadata.target(),
            text.message,
            text.fields
        )
        .replace(['\n', '\r'], "\\n");
        self.0.push(line);
    }
}

type Selected<S> = Filtered<Recorder, LevelFilter, S>;

fn layer_for<S: Subscriber>(ring: &'static Ring) -> Selected<S> {
    Recorder(ring).with_filter(LevelFilter::WARN)
}

/// The layer of the process: warnings and errors only.
pub(crate) fn layer<S: Subscriber>() -> Selected<S> {
    layer_for(RING.get_or_init(|| Ring::new(CAPACITY)))
}

/// What a `log` request answers: the lines, oldest first; `None` when none.
pub(crate) fn answer() -> Option<String> {
    let lines = RING.get()?.lines();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::{Registry, layer::SubscriberExt as _};

    fn ring(capacity: usize) -> &'static Ring {
        Box::leak(Box::new(Ring::new(capacity)))
    }

    #[test]
    fn the_ring_keeps_the_last_hundred() {
        let ring = ring(CAPACITY);
        for number in 0..=CAPACITY {
            ring.push(format!("event {number}"));
        }
        let lines = ring.lines();
        assert_eq!(lines.len(), CAPACITY);
        assert_eq!(lines.first().map(String::as_str), Some("event 1"));
        assert_eq!(lines.last().map(String::as_str), Some("event 100"));
    }

    #[test]
    fn a_long_line_is_cut_on_a_char_boundary() {
        let ring = ring(CAPACITY);
        // two bytes each: the byte the cut lands on is inside a char
        ring.push("é".repeat(MAX_LINE));
        ring.push("a".repeat(MAX_LINE));
        ring.push("a".repeat(MAX_LINE + 1));
        let lines = ring.lines();
        assert_eq!(
            lines.first().map(String::len),
            Some(MAX_LINE - 4 + CUT.len())
        );
        assert!(lines.first().is_some_and(|line| line.ends_with(CUT)));
        assert_eq!(lines.get(1).map(String::len), Some(MAX_LINE));
        assert!(lines.get(1).is_some_and(|line| !line.ends_with(CUT)));
        assert_eq!(lines.get(2).map(String::len), Some(MAX_LINE));
        assert!(lines.get(2).is_some_and(|line| line.ends_with(CUT)));
    }

    #[test]
    fn the_layer_records_warnings_and_errors_with_their_fields_only() {
        let ring = ring(CAPACITY);
        let subscriber = Registry::default().with(layer_for(ring));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("not recorded");
            tracing::debug!("not recorded either");
            tracing::warn!(service = "audio", count = 3, "no sink\nsecond line");
            tracing::error!(target: "atria_x", "failed");
        });
        let lines = ring.lines();
        assert_eq!(lines.len(), 2);
        assert!(
            lines.first().is_some_and(|line| line.contains(" WARN ")
                && line.ends_with("no sink\\nsecond line service=audio count=3")),
            "{lines:?}"
        );
        assert!(
            lines
                .get(1)
                .is_some_and(|line| line.contains(" ERROR atria_x: failed")),
            "{lines:?}"
        );
    }

    #[test]
    fn the_log_filter_does_not_hide_them() {
        use tracing_subscriber::{EnvFilter, Layer as _, fmt};
        let ring = ring(CAPACITY);
        let quiet = fmt::layer()
            .with_writer(std::io::sink)
            .with_filter(EnvFilter::new("off"));
        let subscriber = Registry::default().with(quiet).with(layer_for(ring));
        tracing::subscriber::with_default(subscriber, || tracing::warn!("seen"));
        assert_eq!(ring.lines().len(), 1);
    }
}
