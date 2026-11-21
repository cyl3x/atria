//! What the services do when the daemons behind them misbehave: a call that fails, one that is held
//! back, a daemon that leaves the bus and returns. The fakes inject each (docs/testing.md, "Fake
//! services") and the shell is seen through its windows and its stats.

use std::time::{Duration, Instant};

use atria_e2e::{Shell, Times, eventually, eventually_within, expect, repo};
use serde_json::json;

use super::SHELL;

const FAILED: &str = "org.freedesktop.DBus.Error.Failed";

/// Whether the service of `global` says it is available; `None` before it says anything, or when
/// the shell has no such service.
fn availability(shell: &Shell, global: &str) -> Option<bool> {
    shell
        .stats()
        .services
        .iter()
        .find(|service| service.global == global)
        .and_then(|service| service.available)
}

/// NetworkManager refuses `ActivateConnection`: the saved connection's row says why, no device
/// comes up and no dialog opens, and the next activation, which NetworkManager takes, goes
/// through.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_refused_activation_shows_the_reason() {
    let shell = Shell::start(SHELL, repo("examples/features/network"));
    let panel = shell.window("test-network");
    let dialog = shell.window("test-network-secrets");
    panel.wait_until_listed();
    dialog.wait_until_listed();
    shell.wait_until_available("Network");
    let network = shell.fakes().network();

    network.fail(
        "ActivateConnection",
        FAILED,
        "the profile is broken",
        Times::Once,
    );
    panel.id("activate wg-office").click();
    expect(&network)
        .to_have_called("ActivateConnection")
        .times(1);
    expect(panel.id("activation-error wg-office")).to_have_text("failed");
    expect(&dialog).to_be_hidden();
    expect(panel.id("active wg-office")).to_be_absent();

    // the fault is used up: the same click asks for the profile's keys
    panel.id("activate wg-office").click();
    expect(&dialog).to_be_shown();
    expect(dialog.id("title")).to_have_text("wg-office");
    expect(&network)
        .to_have_called("ActivateConnection")
        .times(2);
}

/// A call that takes a second shows `activating…` for its row, and a rescan that remakes the rows
/// meanwhile loses nothing: the attempt isn't the row's.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn an_activation_shows_activating_while_it_lasts_and_a_scan_keeps_it() {
    let shell = Shell::start(SHELL, repo("examples/features/network"));
    let panel = shell.window("test-network");
    let dialog = shell.window("test-network-secrets");
    panel.wait_until_listed();
    dialog.wait_until_listed();
    shell.wait_until_available("Network");
    let network = shell.fakes().network();

    network.delay("ActivateConnection", Duration::from_secs(1), Times::Once);
    panel.id("activate wg-office").click();
    expect(panel.id("activating wg-office")).to_be_visible();
    panel.id("rescan").click();
    expect(panel.id("activating wg-office")).to_be_visible();
    // the call went through: the activation asks for the profile's keys, and the attempt follows
    // it until they are answered
    expect(&dialog).to_be_shown();
    expect(panel.id("activating wg-office")).to_be_visible();
}

/// A `CanSuspend` that takes seconds to answer holds `Session` back, as logind does while polkit
/// decides, and no other service waits for it.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_slow_can_suspend_delays_session_and_no_other_service() {
    const DELAY: Duration = Duration::from_secs(3);
    let session = atria_e2e::Session::require();
    session
        .fakes()
        .logind()
        .delay("CanSuspend", DELAY, Times::Always);

    let started = Instant::now();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    shell.wait_until_available("Network");
    let others_up = started.elapsed();
    // only a verdict reached before the delay ran out says anything of the order
    if others_up < Duration::from_millis(2500) {
        assert_ne!(
            availability(&shell, "Session"),
            Some(true),
            "Session was available {others_up:?} after the start, before CanSuspend answered"
        );
    } else {
        eprintln!("the machine was too slow to tell: Network took {others_up:?}");
    }
    expect(&session.fakes().logind())
        .to_have_called("CanSuspend")
        .times(1);
    eventually_within(DELAY * 4, "Session once CanSuspend answered", || {
        availability(&shell, "Session") == Some(true)
    });
}

/// UPower and the power profiles daemon leave the bus and return: `Power` is unavailable only while
/// neither is there (UPower alone leaving leaves it available), and available again after.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn power_is_unavailable_while_upower_is_off_the_bus_and_available_when_it_returns() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    shell.wait_until_available("Power");
    let upower = shell.fakes().upower();
    let profiles = shell.fakes().power_profiles();

    upower.vanish();
    profiles.vanish();
    eventually("Power to be unavailable", || {
        availability(&shell, "Power") == Some(false)
    });

    profiles.back();
    shell.wait_until_available("Power");
    upower.back();
    shell.wait_until_available("Power");
}

/// The shell's Suspend button calls logind's `Suspend` once, and with what the Session service
/// says: interactive.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_suspend_button_calls_suspend_on_logind_once() {
    let shell = Shell::start(SHELL, repo("examples/features/session"));
    let window = shell.window("test-session");
    window.wait_until_listed();
    shell.wait_until_available("Session");
    let logind = shell.fakes().logind();
    expect(&logind).to_not_have_called("Suspend");

    window.label("suspend").with_role("button").click();
    expect(&logind)
        .to_have_called("Suspend")
        .with_args(json!([true]))
        .times(1);
}

/// A block lock on shutdown shows under the power-off row, and leaves with the lock.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_block_lock_on_shutdown_shows_under_power_off() {
    let shell = Shell::start(SHELL, repo("examples/features/session"));
    let window = shell.window("test-session");
    window.wait_until_listed();
    shell.wait_until_available("Session");
    let logind = shell.fakes().logind();
    let blocker = || window.label("power off blocked by Firefox: downloading");
    expect(blocker()).to_have_count(0);

    logind.holders(&[("shutdown", "Firefox", "downloading", "block")]);
    expect(blocker()).to_have_count(1);

    logind.holders(&[]);
    expect(blocker()).to_have_count(0);
}

/// A blocked power-off is still taken by the "anyway" button, interactively.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn power_off_anyway_calls_power_off_interactively_while_a_lock_blocks_it() {
    let shell = Shell::start(SHELL, repo("examples/features/session"));
    let window = shell.window("test-session");
    window.wait_until_listed();
    shell.wait_until_available("Session");
    let logind = shell.fakes().logind();
    logind.holders(&[("shutdown", "Firefox", "downloading", "block")]);
    window.label("power off anyway").with_role("button").click();
    expect(&logind)
        .to_have_called("PowerOff")
        .with_args(json!([true]))
        .times(1);
}
