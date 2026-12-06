//! `msg stats` lists the programs a config runs: a source's command and a script global's
//! program, with their runs, lines and CPU.

use atria_e2e::{Shell, eventually, repo};
use atria_ipc::{Helper, HelperKind};

use super::SHELL;

fn row(shell: &Shell, kind: HelperKind) -> Option<Helper> {
    shell
        .stats()
        .helpers
        .into_iter()
        .find(|helper| helper.kind == kind)
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_source_and_a_script_show_what_their_programs_cost() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/helper-stats"));
    eventually("both programs' rows to count", || {
        let source = row(&shell, HelperKind::Source);
        let script = row(&shell, HelperKind::Script);
        matches!((source, script), (Some(source), Some(script))
            if source.runs >= 2 && source.cpu_us > 0
                && script.lines >= 20 && script.cpu_us > 0 && script.running == 1)
    });
    let source = row(&shell, HelperKind::Source).unwrap();
    assert!(source.name.starts_with("i=0; while"), "{source:?}");
    assert_eq!(row(&shell, HelperKind::Script).unwrap().name, "Printer");
}
