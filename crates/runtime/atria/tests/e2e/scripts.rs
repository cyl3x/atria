//! Script globals in a running shell: a program starts for a read from a `Logic` window or a
//! window that opens, stops with the last reader, survives a reload that leaves its global as it
//! was, and hears the reads and rate asks of every window joined.

use std::fs;
use std::time::{Duration, Instant};

use atria_e2e::{Shell, eventually, expect, repo};

use super::{SHELL, wait};

const CONFIG: &str = "crates/runtime/atria/tests/e2e/script-programs";

fn log(shell: &Shell) -> String {
    fs::read_to_string(shell.dir().join("shell.log")).unwrap_or_default()
}

fn started(shell: &Shell, global: &str) -> usize {
    shell
        .events()
        .count_with("script_started", |fields| fields["global"] == global)
}

fn stopped(shell: &Shell, global: &str) -> usize {
    shell
        .events()
        .count_with("script_stopped", |fields| fields["global"] == global)
}

/// A `changed` handler in a `Logic` window reads the global when the window is made, which is
/// not the read the program's own `script` makes of its properties.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_script_global_only_a_logic_window_reads_runs_its_program() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let display = shell.window("test-script-programs");
    eventually("the Logic window's read to run the program", || {
        display
            .id("ticks")
            .text()
            .parse::<i32>()
            .is_ok_and(|ticks| ticks >= 2)
    });
    assert_eq!(started(&shell, "Tick"), 1, "{}", log(&shell));
}

/// A window that starts hidden and reads a global starts its program when it opens, and stops it
/// when it closes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn opening_a_panel_that_reads_a_script_global_starts_its_program_and_closing_it_stops_it() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    expect(&shell.window("test-script-programs")).to_be_shown();
    assert_eq!(started(&shell, "Panelled"), 0, "a hidden window's read");

    let panel = shell.window("test-script-panel");
    panel.wait_until_listed();
    shell.show("test-script-panel");
    expect(&panel).to_be_shown();
    eventually("the program to fill the panel", || {
        panel
            .id("panelled")
            .text()
            .parse::<i32>()
            .is_ok_and(|count| count >= 1)
    });
    assert_eq!(started(&shell, "Panelled"), 1);

    shell.hide("test-script-panel");
    expect(&panel).to_be_hidden();
    eventually("the program to stop with the panel", || {
        stopped(&shell, "Panelled") == 1
    });
    assert_eq!(started(&shell, "Panelled"), 1);
}

/// A reload of a config whose script global is as it was leaves the program running: it is not
/// stopped and started, and the other global's program is not either.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_with_a_script_unchanged_does_not_restart_its_program() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let display = shell.window("test-script-programs");
    eventually("the program to run", || {
        display
            .id("ticks")
            .text()
            .parse::<i32>()
            .is_ok_and(|ticks| ticks >= 1)
    });
    let loads = shell.stats().config.loads;

    shell.reload().unwrap();
    eventually("the reload to load", || {
        shell.stats().config.loads == loads + 1
    });
    expect(&shell.window("test-script-programs")).to_be_shown();
    // the reload holds the demand until its windows have drawn, or a second
    wait(Duration::from_millis(1500));

    for global in ["Tick", "Joiner"] {
        assert_eq!(started(&shell, global), 1, "{global}: {}", log(&shell));
        assert_eq!(stopped(&shell, global), 0, "{global}: {}", log(&shell));
    }
}

/// Two windows' reads and rate asks of one global reach its program as one `reads` line: each
/// property once, a rate at the shortest interval, and what a window that closes read goes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_reads_and_rate_asks_of_two_windows_reach_the_program_in_one_reads_line() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let display = shell.window("test-script-programs");
    let line = display.id("line");
    // the program prints each `reads` line back, its quotes as underscores
    eventually("the first window's reads line", || {
        let seen = line.text();
        seen.contains("_a_:null") && seen.contains("_b_:2000") && !seen.contains("_c_")
    });

    let second = shell.window("test-script-second");
    second.wait_until_listed();
    shell.show("test-script-second");
    expect(&second).to_be_shown();
    eventually("the joined reads line", || {
        let seen = line.text();
        seen.contains("_a_:null") && seen.contains("_b_:500") && seen.contains("_c_:null")
    });

    shell.hide("test-script-second");
    expect(&second).to_be_hidden();
    eventually("the second window's reads to go", || {
        let seen = line.text();
        seen.contains("_b_:2000") && !seen.contains("_c_")
    });
}

const CALLS: &str = "crates/runtime/atria/tests/e2e/script-calls";

fn lines(shell: &Shell, file: &str) -> Vec<String> {
    fs::read_to_string(shell.dir().join(file))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn calls_shell() -> Shell {
    let shell = Shell::start(SHELL, repo(CALLS));
    let buttons = shell.window("test-script-calls");
    expect(&buttons).to_be_shown();
    shell.window("test-script-probe").wait_until_listed();
    shell
}

fn picks(shell: &Shell, file: &str) -> Vec<String> {
    lines(shell, file)
        .into_iter()
        .filter(|line| line.contains("\"pick\""))
        .collect()
}

/// A button's window that reads no property of the global still starts the program with its call:
/// each kind runs for the call, its answer reaches the state, and it stops after.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_call_to_a_script_global_nothing_reads_starts_its_program_and_it_stops_after() {
    let shell = calls_shell();
    wait(Duration::from_secs(1));
    for global in ["Pulse", "Follow"] {
        assert_eq!(started(&shell, global), 0, "{global} runs at rest");
    }

    let buttons = shell.window("test-script-calls");
    buttons.id("pulse").click();
    eventually("the call to start the interval program and stop it", || {
        started(&shell, "Pulse") == 1 && stopped(&shell, "Pulse") == 1
    });
    assert_eq!(
        lines(&shell, "pulse.log"),
        ["{\"call\":\"refresh\",\"args\":[]}"],
        "{}",
        log(&shell)
    );

    buttons.id("follow").click();
    eventually("the call to start the followed program", || {
        started(&shell, "Follow") == 1
    });
    eventually("the call to reach the followed program", || {
        lines(&shell, "follow.log").len() == 1
    });
    assert_eq!(
        lines(&shell, "follow.log"),
        ["{\"call\":\"refresh\",\"args\":[]}"],
        "{}",
        log(&shell)
    );

    // the answers were set while nothing read them: a window that opens now finds them
    let probe = shell.window("test-script-probe");
    shell.show("test-script-probe");
    expect(&probe).to_be_shown();
    expect(probe.id("called")).to_have_text("pulsefollow");
}

/// A followed program that prints a line at start and answers a call a second later is still
/// there for the answer.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_followed_program_started_for_a_call_stays_for_a_slow_answer() {
    let shell = calls_shell();
    shell.window("test-script-calls").id("slow").click();
    wait(Duration::from_secs(3));
    let probe = shell.window("test-script-probe");
    shell.show("test-script-probe");
    expect(&probe).to_be_shown();
    expect(probe.id("slow-called")).to_have_text("slow");
}

/// Calls in one handler reach the program in order, and keep it until the last has landed.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn calls_in_a_burst_all_reach_a_program_started_for_them() {
    let shell = calls_shell();
    let buttons = shell.window("test-script-calls");
    let all: Vec<String> = ["1", "2", "3"]
        .map(|n| format!("{{\"call\":\"pick\",\"args\":[{n}]}}"))
        .into();
    buttons.id("pulse-burst").click();
    buttons.id("follow-burst").click();
    eventually("the burst to reach both programs", || {
        picks(&shell, "pulse.log").len() == 3
            && picks(&shell, "follow.log").len() == 3
            && stopped(&shell, "Pulse") == 1
    });
    for file in ["pulse.log", "follow.log"] {
        assert_eq!(picks(&shell, file), all, "{file}: {}", log(&shell));
    }
    assert_eq!(started(&shell, "Follow"), 1);
}

/// A followed program started by one call stops by itself: the call's hold ends 30 s after it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_followed_program_started_for_a_call_stops_without_another_call() {
    let shell = calls_shell();
    shell.window("test-script-calls").id("follow").click();
    eventually("the call to start the program", || {
        started(&shell, "Follow") == 1
    });
    wait(Duration::from_secs(2));
    assert_eq!(stopped(&shell, "Follow"), 0, "{}", log(&shell));
    let called = Instant::now();
    while stopped(&shell, "Follow") == 0 {
        assert!(
            called.elapsed() < Duration::from_secs(35),
            "still running 35 s after the call: {}",
            log(&shell)
        );
        wait(Duration::from_millis(500));
    }
}
