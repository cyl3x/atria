//! Rates a read asks for by itself: the example shell's panel tabs set no demand for traffic, the
//! CPU or the processes, and the demand follows the tab that is open.

use atria_e2e::{Shell, eventually, expect, repo};

use super::{SHELL, demand_of};

fn demands(shell: &Shell, global: &str, property: &str) -> bool {
    demand_of(shell, global).iter().any(|read| read == property)
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_network_tab_asks_traffic_for_its_devices_and_the_system_tab_reads_its_rates() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    assert!(!demands(&shell, "Network", "traffic"));
    assert!(!demands(&shell, "System", "cpu"));

    shell.opens(&panel, || shell.call("panel", &["network"]));
    eventually(
        "the devices' traffic to be live while their tab is open",
        || demands(&shell, "Network", "traffic"),
    );
    shell.call("panel", &["system"]);
    eventually("the traffic to go with the tab", || {
        !demands(&shell, "Network", "traffic")
    });
    eventually(
        "the system tab to want usage and processes at their defaults",
        || demands(&shell, "System", "cpu") && demands(&shell, "System", "processes"),
    );

    shell.call("panel", &["audio"]);
    eventually("the sampling to stop with the tab", || {
        !demands(&shell, "System", "cpu")
    });
    shell.call("panel", &["media"]);
    eventually("the media tab to want the position tick", || {
        demands(&shell, "Media", "position-every")
    });
    shell.hide("atria-panel");
    expect(&panel).to_be_hidden();
    eventually("nothing to count for Media after the hide", || {
        !demands(&shell, "Media", "position-every")
    });
}
