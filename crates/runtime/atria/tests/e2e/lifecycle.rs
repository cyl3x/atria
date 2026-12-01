//! What a reload, a SIGTERM and a window's lifetime do to the services behind the config: a reload
//! that changes nothing leaves a server and its bus name alone, one that drops a global stops its
//! service before the next load starts it, and a window's reads come and go with it.

use std::fs;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use atria_e2e::{Session, Shell, eventually, expect, repo};
use atria_ipc::{self as ipc, Request, Response};
use futures_core::Stream;

use super::{SHELL, copied_config, demand_of, edit_shell_slint, wait};

const SERVER: &str = "crates/runtime/atria/tests/e2e/reload-server";
const NAME: &str = "org.freedesktop.Notifications";
const ACTIVITY: &str = "activity-notification-server";

/// The owner changes of one bus name on the session's bus, seen from a connection of its own.
struct OwnerWatch {
    changes: Arc<Mutex<Vec<(String, String)>>>,
}

impl OwnerWatch {
    /// Subscribed when this returns, so no change after it is missed.
    fn start(session: &Session, name: &'static str) -> Self {
        let changes = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&changes);
        let address = session.session_bus();
        let (ready, subscribed) = mpsc::channel();
        thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async move {
                let connection = zbus::connection::Builder::address(address.as_str())
                    .build()
                    .await
                    .expect("a connection to the session bus");
                let proxy = zbus::fdo::DBusProxy::new(&connection)
                    .await
                    .expect("the bus's own proxy");
                let mut signals = proxy
                    .receive_name_owner_changed()
                    .await
                    .expect("a subscription to owner changes");
                ready.send(()).expect("the test is waiting");
                while let Some(signal) =
                    std::future::poll_fn(|cx| Stream::poll_next(Pin::new(&mut signals), cx)).await
                {
                    let Ok(args) = signal.args() else { continue };
                    if args.name().as_str() == name {
                        let owner = |owner: &Option<zbus::names::UniqueName<'_>>| {
                            owner.as_ref().map(ToString::to_string).unwrap_or_default()
                        };
                        seen.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((owner(&args.old_owner), owner(&args.new_owner)));
                    }
                }
            });
        });
        subscribed.recv().expect("the subscription");
        Self { changes }
    }

    fn changes(&self) -> Vec<(String, String)> {
        self.changes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn log(shell: &Shell) -> String {
    fs::read_to_string(shell.dir().join("shell.log")).unwrap_or_default()
}

fn count_in(log: &str, what: &str) -> usize {
    log.matches(what).count()
}

/// The server's demand as the services' stats list it, read until `during` ends, and whether it
/// was ever empty after it had been there.
fn demand_dips<R>(shell: &Shell, global: &str, during: impl FnOnce() -> R) -> (R, bool) {
    let stop = AtomicBool::new(false);
    let global = global.to_owned();
    let _ = shell;
    thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut seen = false;
            let mut dipped = false;
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Response::Ok {
                    stats: Some(stats), ..
                }) = ipc::send(&Request::Stats)
                {
                    let held = stats
                        .services
                        .iter()
                        .find(|service| service.global == global)
                        .is_some_and(|service| !service.demand.is_empty());
                    dipped |= seen && !held;
                    seen |= held;
                }
                wait(Duration::from_millis(15));
            }
            dipped
        });
        let result = during();
        stop.store(true, Ordering::Relaxed);
        (result, sampler.join().expect("the sampler"))
    })
}

/// A reload that changes nothing leaves a server running, with its bus name and its demand: no
/// owner change on the bus, no stop or start in the log.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_with_the_config_unchanged_keeps_a_server_and_its_bus_name() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(SERVER));
    expect(&shell.window("test-reload-server")).to_be_shown();
    shell.wait_until_available("Notifications");
    eventually("the server to count", || {
        demand_of(&shell, "Notifications") == [ACTIVITY]
    });
    let owner = OwnerWatch::start(&session, NAME);
    let loads = shell.stats().config.loads;

    shell.reload().unwrap();
    eventually("the reload to load", || {
        shell.stats().config.loads == loads + 1
    });
    expect(&shell.window("test-reload-server")).to_be_shown();
    // the reload holds the demand until its windows have drawn, or a second
    wait(Duration::from_millis(1500));

    assert_eq!(owner.changes(), [], "the bus name changed hands");
    assert_eq!(demand_of(&shell, "Notifications"), [ACTIVITY]);
    let log = log(&shell);
    assert_eq!(count_in(&log, "service stopped"), 0, "{log}");
    assert_eq!(
        count_in(&log, "service started service=\"notifications\""),
        1,
        "{log}"
    );
}

/// Two saves 300 to 900 ms apart are two reloads: the server's demand never drops in between, and
/// its bus name never changes hands.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn two_reloads_a_short_time_apart_leave_the_servers_demand_and_name_alone() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(SERVER));
    expect(&shell.window("test-reload-server")).to_be_shown();
    shell.wait_until_available("Notifications");
    eventually("the server to count", || {
        demand_of(&shell, "Notifications") == [ACTIVITY]
    });
    let owner = OwnerWatch::start(&session, NAME);

    let ((), dipped) = demand_dips(&shell, "Notifications", || {
        for pause in [300, 900, 600] {
            shell.reload().unwrap();
            wait(Duration::from_millis(pause));
        }
        wait(Duration::from_millis(1500));
    });

    assert!(!dipped, "the demand dropped between the reloads");
    assert_eq!(owner.changes(), [], "the bus name changed hands");
    assert_eq!(count_in(&log(&shell), "service stopped"), 0);
}

/// A reload that drops the server stops its service, and the reload that brings it back starts it
/// after the stop: the name is released before it is asked for again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_away_from_a_global_and_back_stops_its_service_before_it_starts_again() {
    let session = Session::require();
    let config = copied_config(SERVER);
    let shell = Shell::start(SHELL, config.path());
    shell.wait_until_available("Notifications");
    let owner = OwnerWatch::start(&session, NAME);

    let import = r#"import { NotificationServer } from "@atria/notifications.slint";"#;
    edit_shell_slint(config.path(), import, "");
    edit_shell_slint(config.path(), "NotificationServer { }", "");
    shell.reload().unwrap();
    eventually("the service to stop", || {
        count_in(&log(&shell), "service stopped") == 1
    });
    eventually("the name to be released", || {
        owner.changes().iter().any(|(_, new)| new.is_empty())
    });

    edit_shell_slint(
        config.path(),
        "export component Server inherits Logic {\n",
        "export component Server inherits Logic {\n    NotificationServer { }\n",
    );
    edit_shell_slint(
        config.path(),
        "import { LayerWindow, Logic }",
        &format!("{import}\nimport {{ LayerWindow, Logic }}"),
    );
    shell.reload().unwrap();
    shell.wait_until_available("Notifications");
    eventually("the name to be owned again", || {
        owner
            .changes()
            .last()
            .is_some_and(|(_, new)| !new.is_empty())
    });

    let log = log(&shell);
    let stopped = log.find("service stopped").expect("a stop in the log");
    let started = log
        .match_indices("service started service=\"notifications\"")
        .nth(1)
        .map(|(at, _)| at)
        .expect("a second start in the log");
    assert!(stopped < started, "{log}");
    for refusal in ["taken", "already", "ERROR"] {
        assert!(!log.contains(refusal), "{refusal} in the log:\n{log}");
    }
}

/// `msg why` lists what a window reads and asks once it has drawn, and lists nothing of it after
/// its hide.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn msg_why_lists_a_panels_reads_after_its_frame_and_drops_them_with_its_hide() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    let counts = |shell: &Shell| {
        shell
            .why("Network")
            .windows
            .into_iter()
            .find(|window| window.window == "atria-panel")
    };
    assert!(counts(&shell).is_none(), "a hidden panel counts");

    shell.opens(&panel, || shell.call("panel", &["network"]));
    eventually("the panel's reads and asks", || {
        counts(&shell).is_some_and(|window| {
            window.reads.iter().any(|read| read == "access-points")
                && window.asks.iter().any(|ask| ask.starts_with("traffic("))
        })
    });

    shell.hide("atria-panel");
    expect(&panel).to_be_hidden();
    eventually("the panel's reads to go with the hide", || {
        counts(&shell).is_none()
    });
}

/// Two windows asking at different intervals make the service sample at the shortest.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_rate_ask_keeps_the_shortest_interval_of_the_windows_that_ask() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/rate-asks"));
    expect(&shell.window("test-rate-slow")).to_be_shown();
    expect(&shell.window("test-rate-fast")).to_be_shown();
    let mut last = Vec::new();
    let sampled = (0..250).any(|_| {
        last = shell
            .why("System")
            .work
            .into_iter()
            .map(|item| item.item)
            .collect::<Vec<_>>();
        let held = last.iter().any(|item| item.contains("500ms"))
            && !last.iter().any(|item| item.contains("2000ms"));
        if !held {
            wait(Duration::from_millis(20));
        }
        held
    });
    assert!(sampled, "the service's work: {last:?}");
}

/// A keybinding and a click on a panel each toggle a `State` that an activity element in a `Logic`
/// window follows: the element is placed and withdrawn at once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_keybinding_and_a_click_each_place_and_withdraw_a_logic_windows_element() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/state-activity"));
    let panel = shell.window("test-state-activity");
    expect(panel.id("state")).to_have_text("off");
    let placed = |shell: &Shell| {
        shell.why("Pad").windows.iter().any(|window| {
            window
                .places
                .iter()
                .any(|place| place.starts_with("PadPointer"))
        })
    };
    assert!(!placed(&shell));

    let _toggle = session.bind("Ctrl+Alt+F10", "nop atria call toggle");
    shell.keyboard().chord("Ctrl+Alt+F10");
    expect(panel.id("state")).to_have_text("on");
    eventually("the element to be placed by the keybinding", || {
        placed(&shell)
    });
    shell.keyboard().chord("Ctrl+Alt+F10");
    eventually("the element to be withdrawn by the keybinding", || {
        !placed(&shell)
    });

    panel.id("button").click();
    eventually("the element to be placed by the click", || placed(&shell));
    panel.id("button").click();
    eventually("the element to be withdrawn by the click", || {
        !placed(&shell)
    });
}

/// SIGTERM ends the shell cleanly, also when a reload is under way.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn sigterm_ends_the_shell_with_a_success_status_also_during_a_reload() {
    let shell = Shell::start(SHELL, repo(SERVER));
    expect(&shell.window("test-reload-server")).to_be_shown();
    assert!(shell.terminate().success(), "a plain SIGTERM");

    let shell = Shell::start(SHELL, repo(SERVER));
    expect(&shell.window("test-reload-server")).to_be_shown();
    let reload = thread::spawn(|| ipc::send(&Request::Reload));
    wait(Duration::from_millis(20));
    let status = shell.terminate();
    drop(reload.join());
    assert!(status.success(), "a SIGTERM during a reload: {status}");
}

/// What the service's work says it samples at, from `msg why`.
fn work(shell: &Shell, global: &str) -> Vec<String> {
    shell
        .why(global)
        .work
        .into_iter()
        .map(|item| item.item)
        .collect()
}

/// A reload holds the demand until its windows have drawn, or a second: windows that never draw
/// (the compositor does not answer) leave the demand to the limit, and then it holds what they
/// count, which is nothing before their first frame; the frames bring the new demand.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_whose_windows_never_draw_thaws_after_a_second_and_counts_what_has_drawn() {
    let session = Session::require();
    let config = copied_config("crates/runtime/atria/tests/e2e/reload-powered-off");
    let shell = Shell::start(SHELL, config.path());
    expect(&shell.window("test-powered-off")).to_be_shown();
    eventually("the window's rate to reach the service", || {
        work(&shell, "System")
            .iter()
            .any(|item| item.contains("500ms"))
    });

    edit_shell_slint(config.path(), "500ms", "250ms");
    let frozen = session.freeze_compositor();
    let reload = thread::spawn(|| ipc::send(&Request::Reload));
    wait(Duration::from_millis(500));
    assert!(
        work(&shell, "System")
            .iter()
            .any(|item| item.contains("500ms")),
        "the demand moved before the windows drew or the limit passed"
    );
    let reloaded = Instant::now();
    eventually("the limit to thaw the demand: nothing has drawn", || {
        work(&shell, "System").is_empty()
    });
    let held = reloaded.elapsed() + Duration::from_millis(500);
    assert!(
        held >= Duration::from_millis(700),
        "the demand thawed after {held:?}"
    );
    shell.budget("the frozen demand thaws", held, Duration::from_secs(3));

    drop(frozen);
    drop(reload.join());
    eventually("the drawn windows to bring the new rate", || {
        work(&shell, "System")
            .iter()
            .any(|item| item.contains("250ms"))
    });
}

/// A window on an output that is powered off counts nothing after a reload, and the window on the
/// output that is on counts what it asks.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_with_an_output_powered_off_counts_the_window_on_the_output_that_is_on() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let config = copied_config("crates/runtime/atria/tests/e2e/reload-powered-off");
    let shell = Shell::start(SHELL, config.path());
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let strip = shell.window("test-powered-off");
    expect(strip.clone().on_output(&second).id("state")).to_have_text("shown");
    session.swaymsg(&["output", &second, "power", "off"]);
    expect(strip.clone().on_output(&second).id("state")).to_have_text("hidden");

    edit_shell_slint(config.path(), "500ms", "250ms");
    shell.reload().unwrap();
    expect(strip.clone().on_output(&second).id("state")).to_have_text("hidden");
    eventually("the window on the output that is on to count", || {
        let counting = shell.why("System").windows;
        counting.len() == 1
            && counting
                .iter()
                .all(|window| window.window.ends_with(&first))
            && work(&shell, "System")
                .iter()
                .any(|item| item.contains("250ms"))
    });
}

/// A plain action sent after an action that waits for its activation token arrives after it. The
/// compositor does not answer for a while, so the first waits for its token's timeout; a plain
/// action that overtook it would have run first, and its line would come first.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_plain_action_sent_after_an_action_that_activates_arrives_after_it() {
    let session = Session::require();
    let config = copied_config("crates/runtime/atria/tests/e2e/action-order");
    let written = config.path().join("written");
    edit_shell_slint(config.path(), "@FILE@", &written.to_string_lossy());
    let shell = Shell::start(SHELL, config.path());
    expect(&shell.window("test-action-order")).to_be_shown();
    eventually("the Exec service", || {
        shell
            .stats()
            .services
            .iter()
            .any(|service| service.global == "Exec" && service.running)
    });

    let frozen = session.freeze_compositor();
    shell.call("go", &[]);
    wait(Duration::from_millis(600));
    drop(frozen);
    eventually("both actions to have run", || {
        fs::read_to_string(&written).is_ok_and(|text| text.lines().count() == 2)
    });
    assert_eq!(
        fs::read_to_string(&written).unwrap(),
        "spawned\nplain\n",
        "the actions arrived in the order they were sent"
    );
}

/// What the UI thread spent and how many frames the window drew while `during` ran, as
/// microseconds of CPU for each frame.
fn cpu_per_frame(shell: &Shell, namespace: &str, during: impl FnOnce()) -> u64 {
    let mine = |shell: &Shell| {
        let stats = shell.stats();
        let cpu = stats
            .process
            .thread_cpu
            .iter()
            .find(|thread| thread.name == "atria")
            .map_or(0, |thread| thread.cpu_us);
        let frames = stats
            .windows
            .iter()
            .find(|window| window.namespace == namespace)
            .map_or(0, |window| window.frames.drawn);
        (cpu, frames)
    };
    let (cpu, frames) = mine(shell);
    during();
    let (cpu_after, frames_after) = mine(shell);
    let drawn = frames_after.saturating_sub(frames);
    assert!(drawn >= 30, "the animation drew {drawn} frames");
    cpu_after.saturating_sub(cpu) / drawn
}

/// What the asks of 500 rows add to the UI thread's time for each frame of an animation: the
/// windows settle and the demand is computed on every frame. Measured 0.1 to 0.3 ms in a quiet
/// session, where a frame of the list costs 8 ms.
const ROWS_SETTLE: Duration = Duration::from_millis(2);

/// A 60 fps animation over 500 rows that each ask a source costs the UI thread little more than
/// the same list without asks, and the 500 asks stay counted as they were.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_animation_over_five_hundred_rows_with_an_ask_each_settles_within_a_budget() {
    const WINDOW: Duration = Duration::from_secs(3);
    let config = copied_config("crates/runtime/atria/tests/e2e/rows-animation");
    edit_shell_slint(
        config.path(),
        r#"Sources.output({ input: "row \{row}" }).text == "" ? "off" : "on""#,
        r#""off""#,
    );
    let plain = {
        let shell = Shell::start(SHELL, config.path());
        expect(&shell.window("test-rows")).to_be_shown();
        // the first frames build the rows
        wait(Duration::from_millis(500));
        cpu_per_frame(&shell, "test-rows", || wait(WINDOW))
    };

    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/rows-animation"));
    expect(&shell.window("test-rows")).to_be_shown();
    let asked = |shell: &Shell| {
        shell
            .why("Sources")
            .windows
            .iter()
            .map(|window| window.asks.len())
            .sum::<usize>()
    };
    eventually("the 500 asks to be counted", || asked(&shell) == 500);
    wait(Duration::from_millis(500));
    let asking = cpu_per_frame(&shell, "test-rows", || wait(WINDOW));
    assert_eq!(asked(&shell), 500, "the asks changed during the animation");
    shell.budget(
        "settling 500 asks on every frame",
        Duration::from_micros(asking.saturating_sub(plain)),
        ROWS_SETTLE,
    );
}
