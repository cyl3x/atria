//! Script globals in a running shell: a program starts for a read from a `Logic` window or a
//! window that opens, stops with the last reader, survives a reload that leaves its global as it
//! was, and hears the reads and rate asks of every window joined.

use std::fs;
use std::time::Duration;

use atria_e2e::{Shell, eventually, expect, repo};

use super::{SHELL, wait};

const CONFIG: &str = "crates/runtime/atria/tests/e2e/script-programs";

fn log(shell: &Shell) -> String {
    fs::read_to_string(shell.dir().join("shell.log")).unwrap_or_default()
}

fn started(shell: &Shell, global: &str) -> usize {
    log(shell)
        .matches(&format!("script started global=\"{global}\""))
        .count()
}

fn stopped(shell: &Shell, global: &str) -> usize {
    log(shell)
        .matches(&format!(
            "script stopped: nothing reads or asks it global=\"{global}\""
        ))
        .count()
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
