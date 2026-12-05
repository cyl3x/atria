//! Microseconds from a trigger to the first buffer on a surface that was not mapped at the
//! trigger, read from a `WAYLAND_DEBUG` log (wall-clock time, UTC).

use std::collections::{HashMap, HashSet};

/// What starts the clock of one trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The trigger is its hint.
    Time,
    /// The first left button press after the hint.
    Press,
    /// The first pointer enter after the hint, at the x of the trigger's argument.
    Enter,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Trigger {
    pub(crate) label: String,
    pub(crate) kind: Kind,
    /// Epoch microseconds.
    pub(crate) hint_us: i64,
    pub(crate) arg: String,
}

const DAY_US: i64 = 86_400_000_000;
const U32_US: i64 = 1 << 32;

/// The time of a log line in microseconds, and the period its clock wraps at. libwayland 1.26 and
/// later stamp the time of day, `[HH:MM:SS.uuuuuu]`; earlier ones the epoch's microseconds in an
/// `unsigned int`, as milliseconds, `[%7u.%03u]`.
fn stamp(line: &str) -> Option<(i64, i64)> {
    time_of_day(line)
        .map(|at| (at, DAY_US))
        .or_else(|| truncated(line).map(|at| (at, U32_US)))
}

/// `[ mmmmmm.uuu]` at the start of a line, in microseconds.
fn truncated(line: &str) -> Option<i64> {
    let inner = line.get(..13)?.strip_prefix('[')?.strip_suffix(']')?;
    let (millis, micros) = inner.split_once('.')?;
    let millis = millis.trim_start_matches(' ');
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(millis) || micros.len() != 3 || !digits(micros) {
        return None;
    }
    Some(millis.parse::<i64>().ok()? * 1000 + micros.parse::<i64>().ok()?)
}

/// `[HH:MM:SS.uuuuuu]` at the start of a line, in microseconds into the day.
fn time_of_day(line: &str) -> Option<i64> {
    let head = line.get(..17)?.as_bytes();
    let digit = |at: usize| {
        head.get(at)
            .filter(|byte| byte.is_ascii_digit())
            .map(|byte| i64::from(byte - b'0'))
    };
    let two = |at: usize| Some(digit(at)? * 10 + digit(at + 1)?);
    let separators = head.first() == Some(&b'[')
        && head.get(3) == Some(&b':')
        && head.get(6) == Some(&b':')
        && head.get(9) == Some(&b'.')
        && head.get(16) == Some(&b']');
    if !separators {
        return None;
    }
    let mut micros = 0;
    for at in 10..16 {
        micros = micros * 10 + digit(at)?;
    }
    Some(((two(1)? * 60 + two(4)?) * 60 + two(7)?) * 1_000_000 + micros)
}

/// The digits that start `text`, and the text after them.
fn digits(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    (text.get(..end).unwrap_or(""), text.get(end..).unwrap_or(""))
}

/// Every `prefix` + number in `line`, as the number and what follows it.
fn objects<'a>(line: &'a str, prefix: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let prefix = prefix.to_owned();
    line.match_indices(prefix.as_str())
        .filter_map(|(at, _)| line.get(at + prefix.len()..))
        .map(digits)
        .filter(|(number, _)| !number.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
}

/// The number of the surface a `wl_surface#N` + `call` in `line` names.
fn surface<'a>(line: &'a str, call: &str) -> Option<&'a str> {
    objects(line, "wl_surface#")
        .find(|(_, rest)| rest.starts_with(call))
        .map(|(number, _)| number)
}

/// A press of the left button (code 272): `wl_pointer#N.button(SERIAL, TIME, 272, 1)`.
fn left_press(line: &str) -> bool {
    objects(line, "wl_pointer#").any(|(_, rest)| {
        let Some(args) = rest.strip_prefix(".button(") else {
            return false;
        };
        let (serial, args) = digits(args);
        let Some((time, args)) = args.strip_prefix(", ").map(digits) else {
            return false;
        };
        !serial.is_empty() && !time.is_empty() && args.starts_with(", 272, 1)")
    })
}

fn pointer_enter(line: &str, x: &str) -> bool {
    objects(line, "wl_pointer#").any(|(_, rest)| rest.starts_with(".enter("))
        && line.contains(&format!(", {x}.0"))
}

/// For each trigger in order, the microseconds from its start to the first buffer on a surface
/// that was not mapped then; -1 where no buffer followed.
pub(crate) fn latencies(log: &str, triggers: &[Trigger]) -> Vec<(String, i64)> {
    let mut found = Vec::new();
    let mut mapped: HashSet<&str> = HashSet::new();
    let mut snapshot: HashSet<&str> = HashSet::new();
    // a layer surface's destroy unmaps its surface, which a client may reuse; a renderer that
    // attaches no null buffer first (the software one) leaves that to the destroy
    let mut layers: HashMap<&str, &str> = HashMap::new();
    let mut started = false;
    let mut origin = 0;
    for line in log.lines() {
        let Some((at, period)) = stamp(line) else {
            continue;
        };
        // at or after `from`, within half the clock's period: both clocks wrap
        let since = |from: i64| (at - from).rem_euclid(period);
        let after = |from: i64| since(from) < period / 2;
        let Some(trigger) = triggers.get(found.len()) else {
            break;
        };
        if line.contains(".get_layer_surface(") {
            if let (Some((layer, _)), Some((number, _))) = (
                objects(line, "zwlr_layer_surface_v1#").next(),
                objects(line, "wl_surface#").next(),
            ) {
                layers.insert(layer, number);
            }
        } else if let Some((layer, _)) =
            objects(line, "zwlr_layer_surface_v1#").find(|(_, rest)| rest.starts_with(".destroy("))
        {
            if let Some(number) = layers.remove(layer) {
                mapped.remove(number);
            }
            continue;
        }
        let mut buffer = false;
        let mut touched = None;
        if let Some(number) = surface(line, ".attach(") {
            touched = Some(number);
            buffer = !line.contains("attach(nil");
        } else if let Some(number) = surface(line, ".destroy(") {
            mapped.remove(number);
            continue;
        }
        let hint = trigger.hint_us.rem_euclid(period);
        if !started && after(hint) {
            let start = match trigger.kind {
                Kind::Time => true,
                Kind::Press => left_press(line),
                Kind::Enter => pointer_enter(line, &trigger.arg),
            };
            if start {
                started = true;
                origin = if trigger.kind == Kind::Time { hint } else { at };
                snapshot.clone_from(&mapped);
            }
        }
        if let Some(number) = touched {
            if buffer {
                if started && !snapshot.contains(number) && after(origin) {
                    found.push((trigger.label.clone(), since(origin)));
                    started = false;
                }
                mapped.insert(number);
            } else {
                mapped.remove(number);
            }
        }
    }
    for trigger in triggers.iter().skip(found.len()) {
        found.push((trigger.label.clone(), -1));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(label: &str, kind: Kind, hint_s: i64, arg: &str) -> Trigger {
        Trigger {
            label: label.to_owned(),
            kind,
            hint_us: hint_s * 1_000_000,
            arg: arg.to_owned(),
        }
    }

    // 01:00:00 is 3600 s into the day
    const H: i64 = 3600;

    #[test]
    fn a_stamp_is_the_time_of_day_in_microseconds() {
        assert_eq!(
            stamp("[01:02:03.000456] wl_surface#4.commit()"),
            Some((3_723_000_456, DAY_US))
        );
        assert_eq!(stamp("[1:02:03.000456] x"), None);
        assert_eq!(stamp("no stamp"), None);
        assert_eq!(stamp("[01:02:03.00045] x"), None);
        assert_eq!(stamp(""), None);
    }

    #[test]
    fn a_time_trigger_ends_at_the_first_new_surface_buffer() {
        let log = "\
[01:00:00.100000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
[01:00:01.000500] -> wl_surface#7.attach(wl_buffer#10, 0, 0)
[01:00:01.250000] -> wl_surface#8.attach(wl_buffer#11, 0, 0)
";
        let got = latencies(log, &[trigger("osd", Kind::Time, H + 1, "-")]);
        assert_eq!(got, vec![("osd".to_owned(), 250_000)]);
    }

    #[test]
    fn a_surface_destroyed_or_unmapped_counts_as_new_again() {
        let log = "\
[01:00:00.100000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
[01:00:00.200000] -> wl_surface#7.attach(nil, 0, 0)
[01:00:01.300000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
";
        let got = latencies(log, &[trigger("a", Kind::Time, H + 1, "-")]);
        assert_eq!(got, vec![("a".to_owned(), 300_000)]);
        let log = "\
[01:00:00.100000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
[01:00:00.200000] -> wl_surface#7.destroy()
[01:00:01.300000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
";
        let got = latencies(log, &[trigger("a", Kind::Time, H + 1, "-")]);
        assert_eq!(got, vec![("a".to_owned(), 300_000)]);
    }

    #[test]
    fn a_destroyed_layer_surface_unmaps_the_surface_it_was_made_on() {
        let log = "\
[01:00:00.050000] -> zwlr_layer_shell_v1#6.get_layer_surface(new id zwlr_layer_surface_v1#26, wl_surface#7, nil, 2, \"a\")
[01:00:00.100000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
[01:00:00.200000] -> zwlr_layer_surface_v1#26.destroy()
[01:00:01.300000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)
";
        let got = latencies(log, &[trigger("a", Kind::Time, H + 1, "-")]);
        assert_eq!(got, vec![("a".to_owned(), 300_000)]);
    }

    #[test]
    fn a_press_starts_at_the_left_button_and_an_enter_at_its_x() {
        let log = "\
[01:00:01.000000] wl_pointer#5.button(12, 3456, 273, 1)
[01:00:01.100000] wl_pointer#5.button(13, 3457, 272, 1)
[01:00:01.400000] -> wl_surface#8.attach(wl_buffer#11, 0, 0)
[01:00:02.000000] wl_pointer#5.enter(14, wl_surface#2, 60.0, 1000.0)
[01:00:02.100000] wl_pointer#5.enter(15, wl_surface#2, 195.0, 1000.0)
[01:00:02.600000] -> wl_surface#9.attach(wl_buffer#12, 0, 0)
";
        let got = latencies(
            log,
            &[
                trigger("panel", Kind::Press, H + 1, "-"),
                trigger("tooltip", Kind::Enter, H + 2, "195"),
            ],
        );
        assert_eq!(
            got,
            vec![
                ("panel".to_owned(), 300_000),
                ("tooltip".to_owned(), 500_000)
            ]
        );
    }

    #[test]
    fn a_trigger_without_a_buffer_is_minus_one_and_the_day_wraps() {
        let log = "[00:00:01.000000] -> wl_surface#7.attach(wl_buffer#9, 0, 0)\n";
        let got = latencies(
            log,
            &[
                trigger("late", Kind::Time, H * 24 + 1, "-"),
                trigger("never", Kind::Time, 10, "-"),
            ],
        );
        // the hint is the epoch's, modulo the day
        assert_eq!(got, vec![("late".to_owned(), 0), ("never".to_owned(), -1)]);
        assert_eq!(latencies("", &[]), Vec::new());
    }
    #[test]
    fn an_older_libwayland_stamps_the_epochs_microseconds_modulo_2_32() {
        assert_eq!(
            stamp("[3723000.456] wl_surface#4.commit()"),
            Some((3_723_000_456, U32_US))
        );
        assert_eq!(
            stamp("[      1.500]  -> wl_surface#4.commit()"),
            Some((1_500, U32_US))
        );
        assert_eq!(stamp("[      1.50] x"), None);
        assert_eq!(stamp("[       .500] x"), None);
    }

    #[test]
    fn an_older_libwayland_trace_gives_the_same_latency_across_its_wrap() {
        // the hint 300 µs before the clock wraps, the buffer 1200 µs after it
        let hint_us = U32_US * 400_000 - 300;
        let log = "[      1.200]  -> wl_surface#7.attach(wl_buffer#9, 0, 0)\n";
        let trigger = Trigger {
            label: "osd".to_owned(),
            kind: Kind::Time,
            hint_us,
            arg: "-".to_owned(),
        };
        assert_eq!(latencies(log, &[trigger]), vec![("osd".to_owned(), 1_500)]);
    }
}
