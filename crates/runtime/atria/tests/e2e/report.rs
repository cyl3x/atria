//! `atria report` against a shell in the headless session, and without one.

use std::process::Command;

use atria_e2e::{Session, Shell, expect};

use super::{RELOAD, SHELL, copied_config, edit_shell_slint};

const SECTIONS: [&str; 5] = [
    "## Versions",
    "## Session",
    "## Config",
    "## Running shell",
    "## Recent warnings and errors",
];

/// What `atria report --config config` prints on stdout.
fn report(config: &std::path::Path) -> String {
    let output = Command::new(SHELL)
        .arg("report")
        .arg("--config")
        .arg(config)
        .output()
        .expect("atria report");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn assert_in_order(text: &str, needles: &[&str]) {
    let mut from = 0;
    for needle in needles {
        let at = text
            .get(from..)
            .and_then(|rest| rest.find(needle))
            .unwrap_or_else(|| panic!("`{needle}` after byte {from} of:\n{text}"));
        from += at + needle.len();
    }
}

/// A shell that logged an error: its report has every section, in order, with the error.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_report_of_a_running_shell_has_every_section_and_what_it_logged() {
    let _session = Session::require();
    let config = copied_config(RELOAD);
    let shell = Shell::start(SHELL, config.path());
    expect(&shell.window("test-reload-bar")).to_be_shown();

    // a reload that fails logs `config error` at error level
    edit_shell_slint(config.path(), r#"text: "one";"#, "text: no-such-property;");
    shell.reload().unwrap_err();

    let text = report(config.path());
    eprintln!("{text}");
    assert_in_order(&text, &SECTIONS);
    assert_in_order(
        &text,
        &[
            "- running shell: ",
            "(protocol 1)",
            "- Slint: ",
            "## Session",
            "- WAYLAND_DISPLAY: set",
            "## Config",
            "no-such-property",
            "## Running shell",
            "atria msg status",
            "atria msg stats",
            "## Recent warnings and errors",
            "ERROR",
            "config error",
            "no-such-property",
            "Review this before sharing",
        ],
    );
    assert!(!text.contains("not running"), "{text}");
    assert!(
        text.contains("- compositor: sway 1."),
        "the session's sway names its version:\n{text}"
    );
    if let Ok(home) = std::env::var("HOME") {
        assert!(!text.contains(&home), "{home} is written as ~:\n{text}");
    }
}

/// No shell on the display: the report says so and prints the rest.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_report_without_a_shell_says_not_running_and_prints_the_other_sections() {
    let _session = Session::require();
    let config = copied_config(RELOAD);
    let text = report(config.path());
    eprintln!("{text}");
    assert_in_order(&text, &SECTIONS);
    assert_in_order(
        &text,
        &[
            "- running shell: not running",
            "## Config",
            "no problems",
            "## Running shell",
            "not running",
            "## Recent warnings and errors",
            "not running",
            "Review this before sharing",
        ],
    );
}
