//! `Exec.shell` starts a command line as `Exec.spawn` starts a program.

use std::fs;

use atria_e2e::{Session, Shell, eventually, expect};

use super::{SHELL, copied_config, edit_shell_slint};

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shell_line_gets_an_activation_token() {
    let _session = Session::require();
    let config = copied_config("crates/runtime/atria/tests/e2e/exec-shell");
    let written = config.path().join("written");
    edit_shell_slint(config.path(), "@FILE@", &written.to_string_lossy());
    let shell = Shell::start(SHELL, config.path());
    expect(&shell.window("test-exec-shell")).to_be_shown();
    eventually("the Exec service", || {
        shell
            .stats()
            .services
            .iter()
            .any(|service| service.global == "Exec" && service.running)
    });

    shell.call("go", &[]);
    eventually("the command to write its token", || {
        fs::read_to_string(&written).is_ok_and(|text| text.trim() != "[]" && !text.is_empty())
    });
}
