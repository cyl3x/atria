//! Tools for writing a test with the session in view: a pause between the kit's actions
//! (`ATRIA_TEST_SLOW_MS`) and a stop at the failing expectation (`ATRIA_TEST_PAUSE`), both read
//! once and both off by default (docs/testing.md, "End-to-end tests").

use std::io::{BufRead as _, Write as _};
use std::sync::{Once, OnceLock};
use std::time::Duration;
use std::{env, io, panic};

/// How long the kit waits after each action; zero when `ATRIA_TEST_SLOW_MS` is unset or not a
/// number of milliseconds.
pub(crate) fn slow() -> Duration {
    static SLOW: OnceLock<Duration> = OnceLock::new();
    *SLOW.get_or_init(|| parse_slow(env::var("ATRIA_TEST_SLOW_MS").ok().as_deref()))
}

fn parse_slow(text: Option<&str>) -> Duration {
    text.and_then(|text| text.trim().parse::<u64>().ok())
        .map_or(Duration::ZERO, Duration::from_millis)
}

/// Whether `ATRIA_TEST_PAUSE` asks for a pause: anything but unset, empty or `0`.
fn wants_pause(text: Option<&str>) -> bool {
    text.is_some_and(|text| !text.is_empty() && text != "0")
}

/// With `ATRIA_TEST_PAUSE` set, makes a panic wait for Enter on stdin before it unwinds, so the
/// shell and the session stay as the test saw them. The previous hook runs first, so the message
/// prints as usual; the note goes straight to stderr, past libtest's capture. End of input
/// resumes at once, so a run with no terminal never hangs. Installed once.
pub(crate) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if !wants_pause(env::var("ATRIA_TEST_PAUSE").ok().as_deref()) {
            return;
        }
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            previous(info);
            wait_for_enter();
        }));
    });
}

fn wait_for_enter() {
    let name = atria_headless::Session::current().map(|session| session.name().to_owned());
    let name = name.as_deref().unwrap_or("NAME");
    let note = format!(
        "\ne2e paused at the failure; the shell and the session `{name}` are as the test saw them:\n  \
         headless -n {name} run atria msg elements NAMESPACE\n  \
         headless -n {name} watch\nEnter resumes\n"
    );
    let mut stderr = io::stderr();
    drop(stderr.write_all(note.as_bytes()));
    drop(stderr.flush());
    drop(io::stdin().lock().read_line(&mut String::new()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_motion_is_a_number_of_milliseconds() {
        assert_eq!(parse_slow(None), Duration::ZERO);
        assert_eq!(parse_slow(Some("")), Duration::ZERO);
        assert_eq!(parse_slow(Some("0")), Duration::ZERO);
        assert_eq!(parse_slow(Some("250")), Duration::from_millis(250));
        assert_eq!(parse_slow(Some(" 40\n")), Duration::from_millis(40));
        for bad in ["fast", "-5", "1.5", "10ms"] {
            assert_eq!(parse_slow(Some(bad)), Duration::ZERO, "{bad}");
        }
    }

    #[test]
    fn a_pause_is_asked_for_by_anything_but_nothing_or_zero() {
        assert!(wants_pause(Some("1")));
        assert!(wants_pause(Some("yes")));
        assert!(!wants_pause(None));
        assert!(!wants_pause(Some("")));
        assert!(!wants_pause(Some("0")));
    }
}
