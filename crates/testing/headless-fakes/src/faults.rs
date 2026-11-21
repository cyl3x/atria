//! What a test asks of a fake besides its state: a record of the calls it took, and faults it
//! plays on the next calls. Each fake holds one [`Tape`]; the control protocol (`control.rs`) reads
//! and sets it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

/// The calls a fake keeps; the oldest go first.
pub(crate) const BOUND: usize = 1000;

/// One number for all fakes, so a record of several connections sorts by when the calls came.
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// A call a fake took, as the control protocol reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Record {
    pub(crate) seq: u64,
    /// The caller's unique bus name; empty where the fake has no bus.
    pub(crate) sender: String,
    pub(crate) path: String,
    pub(crate) interface: String,
    pub(crate) member: String,
    /// The arguments, one JSON value each.
    pub(crate) args: Value,
}

impl Record {
    pub(crate) fn new(
        sender: String,
        path: String,
        interface: String,
        member: String,
        args: Value,
    ) -> Self {
        Self {
            seq: SEQUENCE.fetch_add(1, Ordering::Relaxed),
            sender,
            path,
            interface,
            member,
            args,
        }
    }

    /// A request of a fake without a bus: the member is what the request is called.
    pub(crate) fn request(member: &str, args: Value) -> Self {
        Self::new(
            String::new(),
            String::new(),
            String::new(),
            member.to_owned(),
            args,
        )
    }
}

/// How often a fault applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Times {
    Count(u32),
    Always,
}

impl Times {
    /// `"once"`, `"always"`, or a count; `once` without one.
    pub(crate) fn parse(value: Option<&Value>) -> Result<Self, String> {
        match value {
            None => Ok(Self::Count(1)),
            Some(Value::String(text)) if text == "once" => Ok(Self::Count(1)),
            Some(Value::String(text)) if text == "always" => Ok(Self::Always),
            Some(Value::Number(number)) => number
                .as_u64()
                .and_then(|count| u32::try_from(count).ok())
                .filter(|count| *count > 0)
                .map(Self::Count)
                .ok_or_else(|| "times is a count above 0, `once` or `always`".to_owned()),
            Some(other) => Err(format!(
                "times is a count above 0, `once` or `always`, not {other}"
            )),
        }
    }
}

/// What a fault does to a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// Answers with the D-Bus error (or the protocol's own) `error`, saying `message`.
    Fail { error: String, message: String },
    /// Holds the reply back.
    Delay(Duration),
}

#[derive(Debug, Clone)]
pub(crate) struct Fault {
    /// A method's name; `Get` or `Set` with a `property` for a property's.
    pub(crate) member: String,
    pub(crate) property: Option<String>,
    pub(crate) action: Action,
    pub(crate) times: Times,
}

/// What the faults make of one call.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Hit {
    pub(crate) delay: Duration,
    pub(crate) fail: Option<(String, String)>,
}

impl Hit {
    pub(crate) fn is_none(&self) -> bool {
        self.delay.is_zero() && self.fail.is_none()
    }
}

#[derive(Debug, Default)]
struct State {
    log: VecDeque<Record>,
    faults: Vec<Fault>,
}

/// The record of a fake's calls and the faults set on it.
#[derive(Debug, Default)]
pub(crate) struct Tape {
    state: Mutex<State>,
}

impl Tape {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn record(&self, record: Record) {
        let mut state = self.lock();
        if state.log.len() >= BOUND {
            state.log.pop_front();
        }
        state.log.push_back(record);
    }

    pub(crate) fn calls(&self) -> Vec<Record> {
        self.lock().log.iter().cloned().collect()
    }

    pub(crate) fn clear_calls(&self) {
        self.lock().log.clear();
    }

    pub(crate) fn add(&self, fault: Fault) {
        self.lock().faults.push(fault);
    }

    pub(crate) fn clear_faults(&self) {
        self.lock().faults.clear();
    }

    /// What the faults do to a call of `member`, with `property` for a `Get` or `Set`; each fault
    /// that applies counts the call.
    pub(crate) fn hit(&self, member: &str, property: Option<&str>) -> Hit {
        let mut state = self.lock();
        let mut hit = Hit::default();
        for fault in &mut state.faults {
            let applies = fault.member == member
                && fault
                    .property
                    .as_deref()
                    .is_none_or(|wanted| property == Some(wanted));
            if !applies || fault.times == Times::Count(0) {
                continue;
            }
            match &fault.action {
                Action::Delay(delay) => hit.delay += *delay,
                Action::Fail { error, message } => {
                    if hit.fail.is_none() {
                        hit.fail = Some((error.clone(), message.clone()));
                    }
                }
            }
            if let Times::Count(left) = &mut fault.times {
                *left -= 1;
            }
        }
        state.faults.retain(|fault| fault.times != Times::Count(0));
        hit
    }

    #[cfg(test)]
    pub(crate) fn has_faults(&self) -> bool {
        !self.lock().faults.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fail(member: &str, times: Times) -> Fault {
        Fault {
            member: member.to_owned(),
            property: None,
            action: Action::Fail {
                error: "org.example.Error".to_owned(),
                message: "no".to_owned(),
            },
            times,
        }
    }

    #[test]
    fn the_log_keeps_the_order_and_forgets_the_oldest_past_its_bound() {
        let tape = Tape::default();
        for number in 0..BOUND + 5 {
            tape.record(Record::request("Call", json!([number])));
        }
        let calls = tape.calls();
        assert_eq!(calls.len(), BOUND);
        assert_eq!(calls[0].args, json!([5]));
        assert!(calls.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        tape.clear_calls();
        assert_eq!(tape.calls().len(), 0);
    }

    #[test]
    fn a_fault_applies_the_times_it_has() {
        let tape = Tape::default();
        tape.add(fail("Suspend", Times::Count(2)));
        assert!(tape.hit("Resume", None).is_none());
        assert!(!tape.hit("Suspend", None).is_none());
        assert!(!tape.hit("Suspend", None).is_none());
        assert!(tape.hit("Suspend", None).is_none());
        assert!(!tape.has_faults());

        tape.add(fail("Suspend", Times::Always));
        for _ in 0..20 {
            assert!(tape.hit("Suspend", None).fail.is_some());
        }
        tape.clear_faults();
        assert!(tape.hit("Suspend", None).is_none());
    }

    #[test]
    fn a_property_fault_names_the_property() {
        let tape = Tape::default();
        let mut fault = fail("Get", Times::Always);
        fault.property = Some("Percentage".to_owned());
        tape.add(fault);
        assert!(tape.hit("Get", Some("State")).is_none());
        assert!(tape.hit("Get", None).is_none());
        assert!(tape.hit("Get", Some("Percentage")).fail.is_some());
        assert!(tape.hit("Set", Some("Percentage")).is_none());
    }

    #[test]
    fn a_delay_and_a_failure_apply_to_one_call_together() {
        let tape = Tape::default();
        tape.add(Fault {
            member: "Do".to_owned(),
            property: None,
            action: Action::Delay(Duration::from_millis(30)),
            times: Times::Count(1),
        });
        tape.add(fail("Do", Times::Count(1)));
        let hit = tape.hit("Do", None);
        assert_eq!(hit.delay, Duration::from_millis(30));
        assert!(hit.fail.is_some());
        assert!(tape.hit("Do", None).is_none());
    }

    #[test]
    fn times_parse_and_bad_ones_are_refused() {
        assert_eq!(Times::parse(None), Ok(Times::Count(1)));
        assert_eq!(Times::parse(Some(&json!("once"))), Ok(Times::Count(1)));
        assert_eq!(Times::parse(Some(&json!("always"))), Ok(Times::Always));
        assert_eq!(Times::parse(Some(&json!(3))), Ok(Times::Count(3)));
        for bad in [json!(0), json!(-1), json!(1.5), json!("often"), json!([1])] {
            assert!(Times::parse(Some(&bad)).is_err(), "{bad}");
        }
    }
}
