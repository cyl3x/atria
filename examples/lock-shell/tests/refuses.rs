//! The test shell and its fake polkit helper refuse to run outside a headless session, before they
//! lock anything or take a password. These run anywhere: they start the binaries with an
//! environment that is not a session's and see them fail.

use std::process::{Command, Output};

fn refused(output: &Output) -> bool {
    !output.status.success()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A command with none of the session's variables, and the machine's own display and bus kept out
/// of reach: nothing here may connect to either.
fn bare(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .env_remove("ATRIA_TEST_HEADLESS")
        .env_remove("WAYLAND_DISPLAY")
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            "unix:path=/nonexistent/system_bus_socket",
        )
        .env("XDG_RUNTIME_DIR", "/nonexistent");
    command
}

#[test]
fn the_shell_refuses_without_the_session_marker() {
    let output = bare(env!("CARGO_BIN_EXE_lock-shell")).output().unwrap();
    assert!(refused(&output));
    assert!(
        stderr(&output).contains("ATRIA_TEST_HEADLESS is not set"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn the_shell_refuses_a_marker_without_a_display() {
    let dir = tempfile::tempdir().unwrap();
    let output = bare(env!("CARGO_BIN_EXE_lock-shell"))
        .env("ATRIA_TEST_HEADLESS", dir.path())
        .output()
        .unwrap();
    assert!(refused(&output));
    assert!(
        stderr(&output).contains("WAYLAND_DISPLAY is not set"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn the_polkit_helper_refuses_a_bus_that_is_not_a_sessions() {
    let output = Command::new(env!("CARGO_BIN_EXE_headless-polkit-helper"))
        .args(["/run/dbus/system_bus_socket", "nobody"])
        .output()
        .unwrap();
    assert!(refused(&output));
    assert!(
        stderr(&output).contains("not the system bus of a headless session"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn the_keyboard_thief_refuses_outside_a_session() {
    let output = bare(env!("CARGO_BIN_EXE_headless-grab")).output().unwrap();
    assert!(refused(&output));
}
