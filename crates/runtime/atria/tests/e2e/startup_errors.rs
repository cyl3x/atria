//! The built-in error window: what a shell shows when its config doesn't compile, and how a fix
//! replaces it (`crates/runtime/atria/src/error_surface.rs`). The window is the runtime's own, so
//! the tests read its texts through `msg elements atria-error` and its place on the screen from the
//! compositor's picture.

use std::fs;
use std::path::Path;
use std::time::Duration;

use atria_e2e::{Session, Shell, eventually, expect};

use super::{SHELL, copied_config, wait};

const STARTUP: &str = "crates/runtime/atria/tests/e2e/startup-errors";
const ERROR_WINDOW: &str = "atria-error";
/// The error window's background, at a point inside its padding.
const ERROR_BACKGROUND: [u8; 3] = [0x1d, 0x20, 0x21];
/// The bar's background, at the same point once the bar is there.
const BAR_BACKGROUND: [u8; 3] = [0x20, 0x20, 0x20];
const NOT_A_PROPERTY: &str = "no-such-property";

/// Replaces the `text: "one";` of `file` in the copy with a use of a property nobody declared;
/// the line it is on.
fn break_file(config: &Path, file: &str) -> usize {
    let path = config.join(file);
    let text = fs::read_to_string(&path).unwrap();
    let line = text
        .lines()
        .position(|line| {
            line.trim_start().starts_with("Text {") && line.contains(r#"text: "one";"#)
        })
        .unwrap()
        + 1;
    fs::write(
        &path,
        text.replace(r#"{ text: "one";"#, &format!("{{ text: {NOT_A_PROPERTY};")),
    )
    .unwrap();
    line
}

/// Puts back what [`break_file`] replaced.
fn fix_file(config: &Path, file: &str) {
    replace_in(
        config,
        file,
        &format!("text: {NOT_A_PROPERTY};"),
        r#"text: "one";"#,
    );
}

fn replace_in(config: &Path, file: &str, from: &str, to: &str) {
    let path = config.join(file);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{from} in {file}");
    fs::write(&path, text.replace(from, to)).unwrap();
}

/// A shell on `config` that is up though its config doesn't compile.
fn broken_shell(config: &Path, hot: bool) -> Shell {
    let builder = Shell::builder(SHELL, config).config_may_fail();
    if hot { builder.arg("--hot") } else { builder }.start()
}

/// Waits until the error window lists an error in `file` at `line` and says how a fix loads;
/// the compositor shows it (a pixel inside its padding has its background).
fn expect_error_window(
    session: &Session,
    shell: &Shell,
    file: &str,
    line: usize,
    hint: &str,
) -> String {
    let error = shell.window(ERROR_WINDOW);
    let message = error.id("message");
    expect(&error).to_be_shown();
    eventually("the error window to list the error", || {
        message.text().contains(&format!("{file}:{line}:"))
    });
    let shown = message.text();
    assert!(shown.contains(NOT_A_PROPERTY), "{shown}");
    expect(error.id("hint")).to_have_text(hint);
    let output = session.outputs().remove(0);
    eventually("the error window on the screen", || {
        session.pixel(&output, 4, 4) == ERROR_BACKGROUND
    });
    shown
}

/// The error window is gone from the shell and from the screen, where the bar is.
fn expect_bar_instead(session: &Session, shell: &Shell) {
    let bar = shell.window("test-startup-bar");
    expect(&bar).to_be_shown();
    expect(bar.id("version")).to_have_text("one");
    expect(&shell.window(ERROR_WINDOW)).to_be_absent();
    let output = session.outputs().remove(0);
    eventually("the error window gone from the screen", || {
        session.pixel(&output, 4, 4) == BAR_BACKGROUND
    });
}

/// A config that doesn't compile at startup leaves the shell running with the error window, naming
/// the file and line; under `--hot` a save that fixes it replaces the window with the config's.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_config_that_does_not_compile_shows_the_error_window_and_a_save_replaces_it_under_hot() {
    let session = Session::require();
    let config = copied_config(STARTUP);
    let line = break_file(config.path(), "bar.slint");
    let shell = broken_shell(config.path(), true);

    expect_error_window(
        &session,
        &shell,
        "bar.slint",
        line,
        "Save a fix and the config loads again.",
    );
    assert_eq!(shell.stats().config.loads, 0, "nothing loaded");
    expect(&shell.window("test-startup-bar")).to_be_absent();

    fix_file(config.path(), "bar.slint");
    eventually("the save to load the config", || {
        shell.stats().config.loads == 1
    });
    expect_bar_instead(&session, &shell);
}

/// Without `--hot` nothing watches the files: `atria msg reload` refuses while the config is
/// broken, shows the new error in the same window, and loads the fix.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn without_hot_a_reload_updates_the_error_window_and_loads_the_fix() {
    let session = Session::require();
    let config = copied_config(STARTUP);
    let line = break_file(config.path(), "bar.slint");
    let shell = broken_shell(config.path(), false);
    let first = expect_error_window(
        &session,
        &shell,
        "bar.slint",
        line,
        "Fix it and run `atria msg reload`.",
    );

    // another error: the reload is refused with it and the window shows the new one
    replace_in(
        config.path(),
        "bar.slint",
        NOT_A_PROPERTY,
        "another-missing",
    );
    let refused = shell.reload().unwrap_err();
    assert!(
        refused.contains(&format!("bar.slint:{line}:")) && refused.contains("another-missing"),
        "{refused}"
    );
    let message = shell.window(ERROR_WINDOW).id("message");
    eventually("the window to show the new error", || {
        message.text().contains("another-missing")
    });
    assert_ne!(message.text(), first);
    assert_eq!(shell.stats().config.loads, 0);

    // the file is right now, and a save alone loads nothing
    replace_in(
        config.path(),
        "bar.slint",
        "text: another-missing;",
        r#"text: "one";"#,
    );
    wait(Duration::from_millis(600));
    assert_eq!(shell.stats().config.loads, 0, "a save loaded the config");
    assert_eq!(message.count(), 1, "the error window went without a reload");
    expect(&shell.window(ERROR_WINDOW)).to_be_shown();

    shell.reload().unwrap();
    expect_bar_instead(&session, &shell);
    assert_eq!(shell.stats().config.loads, 1);
}

/// A config whose first half compiles and whose deferred half doesn't shows its windows
/// first: when the second half fails, they go and the error window comes, and a fix brings the
/// windows back with the error window gone.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_error_in_the_deferred_half_replaces_the_windows_with_the_error_window() {
    let session = Session::require();
    let config = copied_config(STARTUP);
    let line = break_file(config.path(), "panel.slint");
    let shell = Shell::start(SHELL, config.path());

    expect_error_window(
        &session,
        &shell,
        "panel.slint",
        line,
        "Fix it and run `atria msg reload`.",
    );
    // the first half had loaded: the shell took its windows back when the second failed
    assert_eq!(shell.stats().config.loads, 1);
    expect(&shell.window("test-startup-bar")).to_be_absent();

    fix_file(config.path(), "panel.slint");
    shell.reload().unwrap();
    expect_bar_instead(&session, &shell);
    let panel = shell.window("test-startup-panel");
    panel.wait_until_listed();
    expect(&panel).to_be_hidden();
    shell.show("test-startup-panel");
    expect(&panel).to_be_shown();
    expect(panel.id("version")).to_have_text("one");
}
