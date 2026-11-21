//! The kernel's `struct input_event` on the wire: what evdev nodes deliver, and what the test
//! fakes send in the same format.

use std::ffi::c_long;
use std::mem::size_of;

use crate::codes::{EV_SYN, SYN_REPORT};

/// The timestamp, a `struct timeval` of two `long`s (two kernel `unsigned long`s with 64-bit
/// time on 32-bit systems: the same size).
const TIME: usize = 2 * size_of::<c_long>();
/// One `struct input_event`: the timestamp, then type, code, and value.
pub(crate) const SIZE: usize = TIME + 8;

/// An input event without its timestamp: nothing here needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawEvent {
    pub(crate) kind: u16,
    pub(crate) code: u16,
    pub(crate) value: i32,
}

impl RawEvent {
    pub(crate) const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { kind, code, value }
    }

    /// The end of a frame of events that belong together.
    pub(crate) const REPORT: Self = Self::new(EV_SYN, SYN_REPORT, 0);
}

/// Appends `events` to `bytes` as `struct input_event`s with a zero timestamp.
#[cfg(test)]
pub(crate) fn encode(events: &[RawEvent], bytes: &mut Vec<u8>) {
    for event in events {
        bytes.extend_from_slice(&[0; TIME]);
        bytes.extend_from_slice(&event.kind.to_ne_bytes());
        bytes.extend_from_slice(&event.code.to_ne_bytes());
        bytes.extend_from_slice(&event.value.to_ne_bytes());
    }
}

/// Splits a byte stream into events. An evdev node delivers whole events per read; a socket may
/// split one, so a partial event waits for the rest.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    partial: Vec<u8>,
}

impl Decoder {
    /// Decodes the whole events in `partial` and `bytes`, keeping a trailing part.
    pub(crate) fn push(&mut self, bytes: &[u8], events: &mut Vec<RawEvent>) {
        self.partial.extend_from_slice(bytes);
        let whole = self.partial.len() - self.partial.len() % SIZE;
        events.extend(
            self.partial
                .get(..whole)
                .unwrap_or_default()
                .as_chunks::<SIZE>()
                .0
                .iter()
                .filter_map(decode),
        );
        self.partial.drain(..whole);
    }
}

fn decode(record: &[u8; SIZE]) -> Option<RawEvent> {
    let (_time, body) = record.split_last_chunk::<8>()?;
    let [k0, k1, c0, c1, v0, v1, v2, v3] = *body;
    Some(RawEvent {
        kind: u16::from_ne_bytes([k0, k1]),
        code: u16::from_ne_bytes([c0, c1]),
        value: i32::from_ne_bytes([v0, v1, v2, v3]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::{BTN_SOUTH, EV_ABS, EV_KEY};

    #[test]
    fn an_event_is_a_timeval_and_type_code_value() {
        assert_eq!(SIZE, size_of::<c_long>() * 2 + 8);
        let mut bytes = Vec::new();
        encode(&[RawEvent::new(EV_KEY, BTN_SOUTH, 1)], &mut bytes);
        assert_eq!(bytes.len(), SIZE);
        assert!(bytes.iter().take(TIME).all(|&byte| byte == 0));
        assert_eq!(bytes.get(TIME..TIME + 2), Some(&EV_KEY.to_ne_bytes()[..]));
        assert_eq!(
            bytes.get(TIME + 2..TIME + 4),
            Some(&BTN_SOUTH.to_ne_bytes()[..])
        );
        assert_eq!(bytes.get(TIME + 4..), Some(&1_i32.to_ne_bytes()[..]));
    }

    #[test]
    fn events_split_anywhere_decode_once_complete() {
        let sent = [
            RawEvent::new(EV_ABS, 0, -32768),
            RawEvent::REPORT,
            RawEvent::new(EV_KEY, BTN_SOUTH, 0),
        ];
        let mut bytes = Vec::new();
        encode(&sent, &mut bytes);
        for split in 0..bytes.len() {
            let (first, second) = bytes.split_at(split);
            let mut decoder = Decoder::default();
            let mut events = Vec::new();
            decoder.push(first, &mut events);
            assert_eq!(events.len(), split / SIZE);
            decoder.push(second, &mut events);
            assert_eq!(events, sent);
        }
    }
}
