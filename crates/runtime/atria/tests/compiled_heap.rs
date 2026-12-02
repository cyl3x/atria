//! The compiled config's heap per binding has a ceiling (docs/performance.md). The books are the
//! process's, so this file holds one test: nothing else allocates while it measures.

#![cfg(all(test, target_os = "linux", target_env = "gnu"))]

use std::path::Path;

/// Bytes of heap one binding of `tests/e2e-shell` keeps after the compile, plus 5 %.
const CEILING_BYTES_PER_BINDING: u64 = 4628;

#[test]
fn a_binding_costs_no_more_than_its_ceiling() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/e2e-shell");
    let checked = atria::Shell::builder()
        .config_dir(dir)
        .build()
        .unwrap()
        .check_with_stats()
        .unwrap();
    assert!(!checked.failed(), "{:?}", checked.diagnostics);
    let config = checked.measured.unwrap().config;
    let kept = config
        .after_trim
        .heap
        .in_use
        .saturating_sub(config.before_compile.heap.in_use);
    let per_binding = kept / config.size.bindings;
    eprintln!(
        "{kept} B over {} bindings: {per_binding} B each",
        config.size.bindings
    );
    assert!(
        per_binding <= CEILING_BYTES_PER_BINDING,
        "{per_binding} B per binding exceeds {CEILING_BYTES_PER_BINDING} B"
    );
}
