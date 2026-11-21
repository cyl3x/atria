//! The example shell as a process in a headless session: the config shows, the counter service
//! starts and becomes available, and the shell quits when asked (docs/testing.md, "End-to-end
//! tests"). Ignored elsewhere, since it needs a Wayland display:
//! `headless run cargo test -p custom-service --test headless -- --ignored`.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use atria_e2e::{Shell, eventually, expect, repo};

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_shell_runs_with_its_counter() {
    let shell = Shell::builder(
        env!("CARGO_BIN_EXE_custom-service"),
        repo("examples/custom-service/config"),
    )
    .config_as_first_argument()
    .start();
    expect(&shell.window("custom-service")).to_be_shown();
    // the counter has no availability to report: its first update is the sign that it runs
    eventually("the Counter service", || {
        shell
            .stats()
            .services
            .iter()
            .any(|service| service.global == "Counter" && service.snapshots > 0)
    });
    assert!(shell.quit(), "the shell left with a failure");
}
