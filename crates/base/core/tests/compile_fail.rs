//! The messages the derives and a service's `Surface` give for input they refuse, one case per
//! file in `tests/compile_fail/` with its expected output beside it. `TRYBUILD=overwrite` writes
//! the expected output anew.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::process::Command;

/// The expected output is rustc's wording of the version `rust-toolchain.toml` pins.
fn runs_on_the_pinned_toolchain() -> bool {
    let toolchain = include_str!("../../../../rust-toolchain.toml");
    let pinned = toolchain
        .lines()
        .find_map(|line| line.trim().strip_prefix("channel = \"")?.strip_suffix('"'))
        .expect("a channel in rust-toolchain.toml");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let version = Command::new(rustc)
        .arg("--version")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    let same = version.starts_with(&format!("rustc {pinned} "));
    if !same {
        eprintln!(
            "skipped: the expected messages are those of rustc {pinned}, this is {}",
            version.trim()
        );
    }
    same
}

#[test]
fn wrong_input_is_refused_with_a_message() {
    if runs_on_the_pinned_toolchain() {
        trybuild::TestCases::new().compile_fail("tests/compile_fail/*.rs");
    }
}
