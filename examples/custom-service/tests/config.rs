//! The example's config against the runtime, without a display: it compiles only where the
//! counter is registered, and its windows can be created.

use std::assert_matches;
use std::path::Path;

use atria::Shell;

fn config() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("config")
}

#[test]
fn the_config_needs_the_counter() {
    let without = Shell::builder()
        .config_dir(config())
        .build()
        .expect("building")
        .check()
        .expect("checking");
    assert!(
        without.failed()
            && without
                .diagnostics
                .iter()
                .any(|diagnostic| atria::check::line(diagnostic).contains("counter.slint")),
        "{:?}",
        without.diagnostics
    );
}

#[test]
fn the_config_passes_with_the_counter_and_checks_again() {
    let shell = custom_service::builder()
        .config_dir(config())
        .build()
        .expect("building");
    for _ in 0..2 {
        let checked = shell.check().expect("checking");
        assert!(!checked.failed(), "{:?}", checked.diagnostics);
        let lints: Vec<_> = (checked.diagnostics.iter())
            .filter(|diagnostic| diagnostic.code.is_some())
            .collect();
        assert!(lints.is_empty(), "{lints:?}");
    }
}

#[test]
fn the_same_global_twice_is_refused() {
    let twice = custom_service::builder().service::<custom_service::Counter>(());
    let error = twice.build().expect_err("a second Counter");
    assert_matches!(error, atria::Error::Duplicate(_));
}
