//! A call or an action counts its window until it is done: a call that reaches a hidden window
//! finds the services current, and an action that its window hides after at once still brings its
//! status back (docs/testing.md, "End-to-end tests"). The config is `e2e/hold`.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use atria_e2e::{Session, Shell, eventually, expect, repo};

use super::{SHELL, demand_of, wait};

const CONFIG: &str = "crates/runtime/atria/tests/e2e/hold";
const SWITCHER: &str = "test-hold-switcher";
const SHOT: &str = "test-hold-shot";
const NOTICE: &str = "test-hold-notice";
const MENU: &str = "test-hold-menu";
const PICKER: &str = "test-hold-picker";
const POWER: &str = "test-hold-power";

/// Above this the first call to a hidden switcher is the next unit's, a static read set per
/// handler (the report says the number).
const FIRST_CALL_NOTE: Duration = Duration::from_millis(30);

fn started() -> Shell {
    let shell = Shell::start(SHELL, repo(CONFIG));
    expect(&shell.window("test-hold-anchor")).to_be_shown();
    for namespace in [
        SWITCHER,
        SHOT,
        NOTICE,
        MENU,
        "test-hold-silent",
        "test-hold-printed",
    ] {
        shell.window(namespace).wait_until_listed();
    }
    shell
}

fn log(shell: &Shell) -> String {
    fs::read_to_string(shell.dir().join("shell.log")).unwrap_or_default()
}

/// How often a hold gave up waiting, for `reason`: `delivery` of a service's data or `quiet`.
fn timed_out(shell: &Shell, reason: &str) -> usize {
    shell
        .events()
        .count_with("hold_timed_out", |fields| fields["reason"] == reason)
}

fn stopped_count(shell: &Shell, global: &str) -> usize {
    shell
        .events()
        .count_with("script_stopped", |fields| fields["global"] == global)
}

fn started_count(shell: &Shell, global: &str) -> usize {
    shell
        .events()
        .count_with("script_started", |fields| fields["global"] == global)
}

/// Nothing counts `global` and no window is listed for it: idle at zero.
fn idle(shell: &Shell, global: &str) -> bool {
    demand_of(shell, global).is_empty() && shell.why(global).windows.is_empty()
}

/// Nothing counts the script global `global`: its program stopped.
fn stopped(shell: &Shell, global: &str) -> bool {
    demand_of(shell, global).is_empty() && stopped_count(shell, global) > 0
}

fn listed(answer: Option<String>) -> usize {
    answer
        .and_then(|answer| answer.parse().ok())
        .expect("a number of windows")
}

/// A switcher's first Alt+Tab answers with the windows there are, not with the empty list that
/// nothing kept current.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_first_call_to_a_hidden_window_finds_the_services_current() {
    let shell = started();
    assert!(idle(&shell, "Compositor"), "nothing reads it yet");
    let called = Instant::now();
    let answer = shell.call("hold-list", &[]);
    let took = called.elapsed();
    eprintln!("e2e hold: the first call to a hidden switcher took {took:?}");
    assert!(
        listed(answer) >= 1,
        "the anchor window is listed on the first call"
    );
    if took > FIRST_CALL_NOTE {
        eprintln!("e2e hold: above {FIRST_CALL_NOTE:?}: a static read set per handler is next");
    }
    shell.budget(
        "the first call to a hidden switcher",
        took,
        Duration::from_millis(200),
    );
    assert!(
        !log(&shell).contains("didn't deliver in time"),
        "{}",
        log(&shell)
    );
}

/// A sway binding's call (`nop atria call`, no process) holds the hidden window's reads as a call
/// through the socket does.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_bindings_call_to_a_hidden_window_finds_the_services_current() {
    let session = Session::require();
    let shell = started();
    assert!(idle(&shell, "Compositor"), "nothing reads it yet");
    let _note = session.bind("Ctrl+Alt+F10", "nop atria call hold-note");
    shell.keyboard().chord("Ctrl+Alt+F10");
    let seen = shell.window("test-hold-anchor").id("seen");
    eventually("the binding's handler to run", || {
        seen.text().starts_with("listed ")
    });
    assert_ne!(seen.text(), "listed 0", "the anchor window is listed");
}

/// The hold ends with the handler: nothing is counted for the service afterwards.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_hold_of_a_call_ends_with_its_handler() {
    let shell = started();
    assert!(listed(shell.call("hold-list", &[])) >= 1);
    eventually("the service to be counted by no window", || {
        idle(&shell, "Compositor") && idle(&shell, "Capture")
    });
    // and again: each call holds and ends
    assert!(listed(shell.call("hold-list", &[])) >= 1);
    eventually("nothing counted after the second call", || {
        idle(&shell, "Compositor")
    });
}

/// A program that prints nothing never delivers: the call runs after the bound with the data as
/// it is, and the log names the service.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_runs_after_the_bound_when_a_service_never_delivers() {
    let shell = started();
    let called = Instant::now();
    let answer = shell.call("hold-silent", &[]);
    let took = called.elapsed();
    assert_eq!(answer.as_deref(), Some("0"));
    assert!(
        took >= Duration::from_millis(180),
        "the call waited for the bound: {took:?}"
    );
    shell.budget("a call past a silent service", took, Duration::from_secs(2));
    let log = log(&shell);
    assert!(log.contains("didn't deliver in time"), "{log}");
    assert_eq!(timed_out(&shell, "delivery"), 1, "{log}");
    assert!(
        log.contains("Silent"),
        "the warning names the service: {log}"
    );
    eventually("the program to stop with the hold", || {
        stopped(&shell, "Silent")
    });
}

/// A script global delivers at the first line its program prints.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_to_a_hidden_window_waits_for_a_programs_first_line() {
    let shell = started();
    let called = Instant::now();
    assert_eq!(shell.call("hold-printed", &[]).as_deref(), Some("7"));
    shell.budget(
        "a call that waits for a first line",
        called.elapsed(),
        Duration::from_millis(190),
    );
    assert!(!log(&shell).contains("didn't deliver in time"));
    eventually("the program to stop with the hold", || {
        stopped(&shell, "Printer")
    });
}

/// A call that reaches a shown window adds no hold and no wait.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_to_a_shown_window_adds_no_demand_change() {
    let shell = started();
    let switcher = shell.window(SWITCHER);
    shell.show(SWITCHER);
    expect(&switcher).to_be_shown();
    eventually("the shown window to count the windows it lists", || {
        !demand_of(&shell, "Compositor").is_empty()
    });
    let counted = |shell: &Shell| {
        shell
            .stats()
            .services
            .iter()
            .find(|service| service.global == "Compositor")
            .map(|service| (service.demand.clone(), service.demanded_by.clone()))
    };
    let kept = counted(&shell);
    assert!(listed(shell.call("hold-list", &[])) >= 1);
    assert_eq!(counted(&shell), kept, "the call changed nothing it counts");
    assert!(!log(&shell).contains("didn't deliver in time"));
}

/// A handler that shows its window: the work the hold started goes on into the window's own
/// count, with no stop and start between.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_that_shows_its_window_starts_the_work_once() {
    let shell = started();
    let switcher = shell.window(SWITCHER);
    let stop = AtomicBool::new(false);
    let (listed_windows, dipped) = thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let (mut seen, mut dipped) = (false, false);
            while !stop.load(Ordering::Relaxed) {
                let held = !demand_of(&shell, "Compositor").is_empty();
                dipped |= seen && !held;
                seen |= held;
                wait(Duration::from_millis(5));
            }
            dipped
        });
        let answer = shell.call("hold-open", &[]);
        // a window that counts by its own frames: more than the hold's time
        wait(Duration::from_millis(600));
        stop.store(true, Ordering::Relaxed);
        (answer, sampler.join().expect("the sampler"))
    });
    assert!(listed(listed_windows) >= 1);
    expect(&switcher).to_be_shown();
    assert!(
        !dipped,
        "the demand dropped between the hold and the window's own count"
    );
    assert!(
        !demand_of(&shell, "Compositor").is_empty(),
        "the shown window counts"
    );
    shell.call("hold-close", &[]);
    expect(&switcher).to_be_hidden();
    eventually("nothing counted after the window hid", || {
        idle(&shell, "Compositor")
    });
}

/// A reload while a call waits: the call is answered, by the new windows.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_during_a_held_call_still_answers_it() {
    let shell = started();
    let answered = thread::scope(|scope| {
        let call = scope.spawn(|| shell.call("hold-silent", &[]));
        wait(Duration::from_millis(40));
        shell.reload().expect("the reload");
        call.join().expect("the call")
    });
    assert_eq!(answered.as_deref(), Some("0"));
    assert!(
        listed(shell.call("hold-list", &[])) >= 1,
        "the new windows answer"
    );
}

fn grab_a_still(shell: &Shell) {
    let shot = shell.window(SHOT);
    shell.show(SHOT);
    expect(&shot).to_be_shown();
    eventually("the window to count the still", || {
        !demand_of(shell, "Capture").is_empty()
    });
    shell.call("hold-grab", &[]);
    eventually("the still to be there", || {
        shot.id("still").text() == "a still"
    });
}

/// A window that sends an action and hides at once still hears what the action brings, and the
/// still is held until the file is written and the next action of the chain, which what `saved`
/// sets off sends, has it too.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_actions_status_reaches_a_window_that_hides_at_once() {
    let shell = started();
    grab_a_still(&shell);
    let path = shell.dir().join("shot.png");
    shell.call("hold-keep", &[path.to_str().expect("a path")]);
    expect(&shell.window(SHOT)).to_be_hidden();
    eventually("the file to be written", || path.exists());
    eventually(
        "the hidden window to see `saved`, copy, and see `copied`",
        || shell.window("test-hold-anchor").id("seen").text() == "copied",
    );
}

/// The action's hold ends once the service is quiet: nothing is counted for `Capture` after.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_hold_of_an_action_ends_when_the_service_is_quiet() {
    let shell = started();
    grab_a_still(&shell);
    let path = shell.dir().join("shot.png");
    shell.call("hold-keep", &[path.to_str().expect("a path")]);
    expect(&shell.window(SHOT)).to_be_hidden();
    eventually("the file to be written", || path.exists());
    eventually("nothing counted for Capture after the save", || {
        idle(&shell, "Capture")
    });
    assert_eq!(timed_out(&shell, "quiet"), 0);
}

/// A service with a call that lasts as long as its connection (the notification server's) goes
/// quiet when its action's own work is done: the action's hold ends in well under the bound, with
/// no warning.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_action_of_a_service_with_a_lasting_call_ends_its_hold_at_once() {
    let shell = Shell::builder(SHELL, repo(CONFIG))
        .env("RUST_LOG", "info,atria::services::hold=debug")
        .start();
    shell.window(NOTICE).wait_until_listed();
    shell.wait_until_available("Notifications");
    shell.call("hold-dismiss", &[]);
    let sent = Instant::now();
    eventually("the action's hold to end", || {
        log(&shell).contains("an action's hold ended")
    });
    shell.budget("an action's hold", sent.elapsed(), Duration::from_secs(1));
    assert_eq!(timed_out(&shell, "quiet"), 0, "{}", log(&shell));
}

/// A handler that shows its window turns an `if` true that reads a script global and a service
/// global: the work the hold started goes on into the window's count, with no stop and start.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_that_shows_a_reader_in_an_if_starts_the_work_once() {
    let shell = started();
    shell.call("hold-menu", &[]);
    expect(&shell.window(MENU)).to_be_shown();
    eventually("the shown reader to count the compositor", || {
        !demand_of(&shell, "Compositor").is_empty() && !demand_of(&shell, "Lister").is_empty()
    });
    // past the frames that settle the window
    wait(Duration::from_millis(600));
    assert_eq!(started_count(&shell, "Lister"), 1);
    assert_eq!(stopped_count(&shell, "Lister"), 0);
    assert!(!demand_of(&shell, "Compositor").is_empty(), "still counted");
}

/// The asks a script program was told, one line each.
fn asks(shell: &Shell) -> usize {
    fs::read_to_string(shell.dir().join("asks.log"))
        .unwrap_or_default()
        .matches("forecast")
        .count()
}

/// A call to a hidden window holds what its handler can read, not the asks its bindings made
/// while it was shown: an ask answers a binding, and the window counts its own once it shows.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_to_a_hidden_window_does_not_make_the_asks_it_made_when_shown() {
    let shell = started();
    shell.show(PICKER);
    expect(&shell.window(PICKER)).to_be_shown();
    eventually("the program to be asked", || asks(&shell) == 1);
    shell.hide(PICKER);
    expect(&shell.window(PICKER)).to_be_hidden();
    eventually("the program to stop with the window", || {
        stopped(&shell, "Slow")
    });
    let called = Instant::now();
    shell.call("hold-pick", &[]);
    shell.budget(
        "a call to a stopped program's window",
        called.elapsed(),
        Duration::from_millis(150),
    );
    // the program started again for the read, and was told no ask
    eventually("the program to start again", || {
        started_count(&shell, "Slow") == 2
    });
    wait(Duration::from_millis(300));
    assert_eq!(asks(&shell), 1, "the hold asked again");
}

/// A call that shows its window makes `Session` read logind once: the hold's read goes on into
/// the window's, and the narrowing between them starts nothing again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_that_shows_its_window_makes_a_service_read_once() {
    let _session = Session::require();
    let shell = Shell::builder(SHELL, repo(CONFIG))
        .env("RUST_LOG", "info,atria_session=debug")
        .start();
    shell.window(POWER).wait_until_listed();
    shell.wait_until_available("Session");
    let reads = || log(&shell).matches("method=\"CanPowerOff\"").count();
    let before = reads();
    shell.call("hold-power", &[]);
    expect(&shell.window(POWER)).to_be_shown();
    eventually("the service to read", || reads() > before);
    wait(Duration::from_millis(600));
    assert_eq!(reads() - before, 1, "{}", log(&shell));
}
