//! The binary answers as the Calculator service's helper instead of starting a shell.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn the_binary_run_as_calculate_evaluates_an_expression() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_custom-service"))
        .arg("calculate")
        // without the helper this would start a shell: an empty environment keeps it off the
        // desktop's compositor, session bus and runtime directory; numbat's prelude needs the zones
        .env_clear()
        .envs(std::env::var_os("TZDIR").map(|dir| ("TZDIR", dir)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(output.next().unwrap().unwrap(), r#"{"ready":true}"#);
    writeln!(input, r#"{{"id":1,"expression":"1 + 1"}}"#).unwrap();
    assert_eq!(output.next().unwrap().unwrap(), r#"{"id":1,"value":"2"}"#);
    drop(input);
    assert!(child.wait().unwrap().success());
}
