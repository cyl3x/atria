//! The tray service on the private session bus of a headless session (docs/testing.md, "Headless
//! session"), with a real libayatana-appindicator item (`tests/indicator.py`) as the application.
//! Ignored by default; build the item, then run it inside a session:
//!
//! ```text
//! indicator=$(nix build --no-link --print-out-paths --impure --expr \
//!   "import ./crates/services/tray/tests/indicator.nix \
//!    { flake = builtins.getFlake \"git+file://$PWD\"; }")
//! ATRIA_TEST_TRAY_INDICATOR=$indicator headless -n NAME run \
//!   cargo test -p atria-tray --test headless -- --ignored --nocapture
//! ```
//!
//! It refuses to run anywhere else: the bus is the session's own socket, never one from the
//! environment, and the item is given that bus explicitly.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::io::{BufRead, BufReader, Lines};
use std::process::{Child, ChildStdout, Command as Process, Stdio};
use std::time::Duration;

use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::{FunctionOver as _, Wants};
use atria_core::spawn_blocking;
use atria_e2e::Session;
use atria_test_support::{Running, until};
use atria_tray::{
    Category, Item, Menu, MenuClicked, MenuEntryKind, Status, ToggleKind, ToggleState, Tray,
    TrayConfig, TrayImages, TrayMenuRow, TrayState, TrayView, TrayWatcher,
};
use tokio::task::LocalSet;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(20);
/// libappindicator's object path for the id `atria-e2e`: it replaces what a path can't hold.
const PATH: &str = "/org/ayatana/NotificationItem/atria_e2e";

/// The indicator's process, killed by its pid when the test ends or panics.
struct IndicatorProcess(Child);

impl Drop for IndicatorProcess {
    fn drop(&mut self) {
        // the process may be gone already
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// The next line the item prints.
async fn next_line(
    lines: Lines<BufReader<ChildStdout>>,
) -> (String, Lines<BufReader<ChildStdout>>) {
    timeout(
        PATIENCE,
        spawn_blocking(move || {
            let mut lines = lines;
            let line = lines.next().unwrap().unwrap();
            (line, lines)
        }),
    )
    .await
    .expect("the item printed nothing")
    .unwrap()
}

/// What a `Logic` window that hosts the tray places, and whether a window reads the items.
fn watching(reading: bool) -> DemandOf<Tray> {
    let wants = Wants::default().place(TrayWatcher);
    Demand {
        wants: if reading {
            wants.read(TrayView::ITEMS, None)
        } else {
            wants
        },
        queries: Vec::new(),
    }
}

/// The service on `bus`, once it's available.
async fn start(bus: &str) -> Running<Tray> {
    let mut running = Running::start(TrayConfig::new(bus.to_owned(), 32));
    running.mailbox.demand(watching(false));
    timeout(PATIENCE, running.until_available())
        .await
        .expect("the service never became available");
    running
}

/// Checks the menu `tests/indicator.py` builds and returns the id of its "Open" entry.
fn check_menu(menu: &TrayMenuRow) -> i32 {
    println!("{:#?}", menu.entries);
    let top: Vec<_> = menu
        .entries
        .iter()
        .filter(|entry| entry.depth == 0)
        .map(|entry| (entry.kind, entry.label.as_str()))
        .collect();
    assert_eq!(
        top,
        [
            (MenuEntryKind::Standard, "Open"),
            (MenuEntryKind::Separator, ""),
            (MenuEntryKind::Standard, "Enabled"),
            (MenuEntryKind::Standard, "More"),
        ]
    );
    let find = |label: &str| {
        menu.entries
            .iter()
            .find(|entry| entry.label == label)
            .unwrap()
    };
    assert_eq!(find("Enabled").toggle, ToggleKind::Checkmark);
    assert_eq!(find("Enabled").toggle_state, ToggleState::On);
    assert!(find("More").submenu_offered);
    find("Open").id
}

fn ours(state: &TrayState) -> Option<&Item> {
    state.items.iter().find(|item| item.id == "atria-e2e")
}

#[tokio::test]
#[ignore = "end-to-end: runs in a headless session with ATRIA_TEST_TRAY_INDICATOR set (docs/testing.md)"]
async fn a_libappindicator_item_shows_with_its_menu_and_changes() {
    LocalSet::new().run_until(scenario()).await;
}

async fn scenario() {
    let session = Session::require();
    let bus = session.session_bus();
    let indicator =
        std::env::var_os("ATRIA_TEST_TRAY_INDICATOR").expect("ATRIA_TEST_TRAY_INDICATOR is unset");
    let mut running = start(&bus).await;

    let mut child = IndicatorProcess(
        Process::new(indicator)
            // asks for attention after 2 s
            .arg("2")
            .env("DBUS_SESSION_BUS_ADDRESS", &bus)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
    let (line, lines) = next_line(lines).await;
    assert_eq!(line, "indicator running");

    // the session's fakes serve tray items too: this one is found by its id
    let state = until(&mut running.snapshot, |state| ours(state).is_some()).await;
    let item = ours(&state).unwrap().clone();
    println!("{item:#?}");
    assert!(
        item.key.0.starts_with(":1.") && item.key.0.ends_with(PATH),
        "{}",
        item.key
    );
    assert_eq!(item.id, "atria-e2e");
    assert_eq!(item.title, "E2E Indicator");
    assert_eq!(item.category, Category::Hardware);
    assert_eq!(item.icon.as_ref().unwrap().name, "network-wireless");
    assert!(item.has_menu);

    // libappindicator has no Activate, and the menu is read while a window reads the items
    running.mailbox.demand(watching(true));
    let ask = Menu {
        item_id: item.key.0.clone(),
    };
    let menu = |state: &TrayState| ask.answer_over(state, &TrayImages::default());
    let state = until(&mut running.snapshot, |state| {
        !menu(state).entries.is_empty()
    })
    .await;
    let open = check_menu(&menu(&state));
    running.mailbox.act(MenuClicked {
        item_id: item.key.0.clone(),
        entry_id: open,
    });
    let (line, lines) = next_line(lines).await;
    assert_eq!(line, "clicked: Open");
    running.mailbox.demand(watching(false));

    let (line, _lines) = next_line(lines).await;
    assert_eq!(line, "status: attention");
    let state = until(&mut running.snapshot, |state| {
        ours(state).is_some_and(|item| {
            item.status == Status::NeedsAttention && item.attention_icon.is_some()
        })
    })
    .await;
    assert_eq!(
        ours(&state).unwrap().attention_icon.as_ref().unwrap().name,
        "dialog-warning"
    );

    drop(child);
    until(&mut running.snapshot, |state| ours(state).is_none()).await;
    running.shutdown().await;
}
