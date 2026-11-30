//! A shell restarted on what its last run saved: `Saved`, do-not-disturb and its lease load in the
//! next run, and a file the last run left broken (a crash mid-write, a full disk, a hand edit)
//! never stops the shell: it starts on defaults, logs one warning naming the file, and the next
//! write repairs it. The greeter's memory has its own tests in `atria-greetd`.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use atria_e2e::{Shell, Window, eventually, expect, repo};

use super::SHELL;

const CONFIG: &str = "crates/runtime/atria/tests/e2e/restart";
const SAVED: &str = "saved.json";
const SETTINGS: &str = "notifications.json";
const LEASE: &str = "leases/do-not-disturb.json";

fn start(state: &Path) -> Shell {
    Shell::builder(SHELL, repo(CONFIG))
        .env("XDG_STATE_HOME", state.to_string_lossy())
        .start()
}

/// What the window shows of the kept values.
#[derive(Clone, Copy)]
struct Kept {
    name: &'static str,
    count: u32,
    tags: &'static str,
    dnd: &'static str,
    lease: &'static str,
}

const NOTHING: Kept = Kept {
    name: "",
    count: 0,
    tags: ",",
    dnd: "off",
    lease: "none",
};

fn expect_kept(panel: &Window, kept: Kept) {
    expect(panel.id("name")).to_have_text(&format!("name {}", kept.name));
    expect(panel.id("count")).to_have_text(&format!("count {}", kept.count));
    expect(panel.id("tags")).to_have_text(&format!("tags {}", kept.tags));
    expect(panel.id("dnd")).to_have_text(&format!("dnd {}", kept.dnd));
    expect(panel.id("lease")).to_have_text(&format!("lease {}", kept.lease));
}

/// Every file the shell keeps parses. The temporary file of a write the kill cut off is not one the
/// shell reads, so it may be half written.
fn assert_files_whole(state: &Path) {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if !entry.file_name().to_string_lossy().starts_with(".tmp") {
                found.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&state.join("atria"), &mut files);
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            serde_json::from_str::<serde_json::Value>(&text).is_ok(),
            "{} is not whole: {text:?}",
            file.display()
        );
    }
}

fn written(state: &Path, file: &str, needle: &str) -> bool {
    fs::read_to_string(state.join("atria").join(file)).is_ok_and(|text| text.contains(needle))
}

/// What a restart leaves of everything the shell keeps.
const LEFT: Kept = Kept {
    name: "alpha",
    count: 42,
    tags: "x,y",
    dnd: "on",
    lease: "held",
};

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_clean_restart_reads_back_what_the_last_run_left() {
    let state = tempfile::tempdir().unwrap();
    let shell = start(state.path());
    let panel = shell.window("test-restart");
    expect_kept(&panel, NOTHING);
    shell.call("save", &["alpha", "42", "x", "y"]);
    shell.call("lease-dnd", &["3600"]);
    expect_kept(&panel, LEFT);
    // the quit writes what the one-second delay has not
    assert!(shell.quit());

    let shell = start(state.path());
    let panel = shell.window("test-restart");
    expect_kept(&panel, LEFT);
    assert_eq!(shell.log_count("WARN"), 0, "{}", shell.log_text());

    // the lease's restore came back with it
    shell.call("release-dnd", &[]);
    expect_kept(
        &panel,
        Kept {
            dnd: "off",
            lease: "none",
            ..LEFT
        },
    );
    assert!(shell.quit());
}

/// SIGKILL right after a write, and right after the call that starts it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_killed_shell_leaves_the_old_value_or_the_new_never_a_broken_file() {
    let state = tempfile::tempdir().unwrap();
    let shell = start(state.path());
    shell.call("save", &["v0", "10", "t0", "u0"]);
    eventually("the first write", || written(state.path(), SAVED, "v0"));
    shell.kill();
    let mut current = 0;

    for round in 1..=3 {
        let shell = start(state.path());
        let panel = shell.window("test-restart");
        let (name, count, tags) = (
            format!("v{round}"),
            (round + 10).to_string(),
            (format!("t{round}"), format!("u{round}")),
        );
        shell.call("save", &[&name, &count, &tags.0, &tags.1]);
        shell.call("lease-dnd", &["3600"]);
        // the second round waits for the write the others cut short
        if round == 2 {
            eventually("the write", || written(state.path(), SAVED, &name));
        }
        drop(panel);
        shell.kill();
        assert_files_whole(state.path());

        let shell = start(state.path());
        let panel = shell.window("test-restart");
        let seen = panel.id("name").text();
        let old = format!("name v{current}");
        let new = format!("name v{round}");
        assert!(
            seen == old || seen == new,
            "neither {old:?} nor {new:?}: {seen:?}"
        );
        let kept = if seen == new { round } else { current };
        expect(panel.id("count")).to_have_text(&format!("count {}", kept + 10));
        expect(panel.id("tags")).to_have_text(&format!("tags t{kept},u{kept}"));
        // the settings and the lease are two files: any of these is a whole state
        let dnd_and_lease = (panel.id("dnd").text(), panel.id("lease").text());
        assert!(
            matches!(
                (dnd_and_lease.0.as_str(), dnd_and_lease.1.as_str()),
                ("dnd off" | "dnd on", "lease none") | ("dnd on", "lease held")
            ),
            "{dnd_and_lease:?}"
        );
        current = kept;
        shell.kill();
    }
}

#[derive(Clone, Copy, Debug)]
enum Damage {
    Truncated,
    Garbage,
    WrongShape,
    Huge,
    Directory,
    Unreadable,
}

const DAMAGES: [Damage; 6] = [
    Damage::Truncated,
    Damage::Garbage,
    Damage::WrongShape,
    Damage::Huge,
    Damage::Directory,
    Damage::Unreadable,
];

fn damage(file: &Path, how: Damage) {
    match how {
        Damage::Truncated => {
            let bytes = fs::read(file).unwrap();
            fs::write(file, &bytes[..bytes.len() / 2]).unwrap();
        }
        Damage::Garbage => fs::write(file, b"\x00\xff not json \x01{{{").unwrap(),
        Damage::WrongShape => fs::write(file, b"[1, 2, 3]").unwrap(),
        Damage::Huge => fs::write(file, vec![b'x'; 50 * 1024 * 1024]).unwrap(),
        Damage::Directory => {
            fs::remove_file(file).unwrap();
            fs::create_dir(file).unwrap();
        }
        Damage::Unreadable => fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap(),
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A run with `file` broken each way: on defaults, one warning naming the file, and the next write
/// repairs it.
///
/// `seed` makes the run write real files; `kept` is what a start shows of them once `file` is gone;
/// `mend` makes the next run write `file`, and `mended` says it has.
fn survives_damage(
    file: &str,
    seed: impl Fn(&Shell),
    kept: Kept,
    mend: impl Fn(&Shell),
    mended: impl Fn(&str) -> bool,
) {
    let seeded = tempfile::tempdir().unwrap();
    let shell = start(seeded.path());
    seed(&shell);
    // a lease and the settings are written after the call returns
    let seeded_file = seeded.path().join("atria").join(file);
    eventually("the seed's file", || seeded_file.is_file() || file == SAVED);
    assert!(shell.quit());
    let name = Path::new(file).file_name().unwrap().to_str().unwrap();

    for how in DAMAGES {
        let state = tempfile::tempdir().unwrap();
        copy_tree(seeded.path(), state.path());
        let path = state.path().join("atria").join(file);
        damage(&path, how);

        let shell = start(state.path());
        let panel = shell.window("test-restart");
        expect_kept(&panel, kept);
        let warned = || {
            shell
                .log_text()
                .lines()
                .filter(|line| line.contains("WARN") && line.contains(name))
                .count()
        };
        eventually("a warning naming the file", || warned() > 0);
        assert_eq!(warned(), 1, "{how:?}:\n{}", shell.log_text());

        mend(&shell);
        eventually("the file to be written again", || {
            fs::read_to_string(&path).is_ok_and(|text| {
                serde_json::from_str::<serde_json::Value>(&text).is_ok() && mended(&text)
            })
        });
        assert!(shell.quit(), "{how:?}");
        // a file this run wrote is one a restart reads
        let shell = start(state.path());
        assert_eq!(shell.log_count("WARN"), 0, "{how:?}: {}", shell.log_text());
        assert!(shell.quit());
        // the directory goes with its temporary directory; a file mode 000 does too
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_broken_saved_file_starts_empty_and_the_next_write_repairs_it() {
    survives_damage(
        SAVED,
        |shell| {
            shell.call("save", &["alpha", "42", "x", "y"]);
        },
        NOTHING,
        |shell| {
            shell.call("save", &["mended", "7", "p", "q"]);
        },
        |text| text.contains("mended"),
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_broken_settings_file_starts_with_the_defaults_and_the_next_write_repairs_it() {
    survives_damage(
        SETTINGS,
        |shell| {
            shell.call("set-dnd", &["true"]);
        },
        NOTHING,
        |shell| {
            shell.call("set-dnd", &["true"]);
        },
        |text| text.contains("\"do_not_disturb\":true"),
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_broken_lease_file_starts_without_a_lease_and_the_next_write_repairs_it() {
    survives_damage(
        LEASE,
        |shell| {
            shell.call("lease-dnd", &["3600"]);
        },
        Kept {
            dnd: "on",
            ..NOTHING
        },
        |shell| {
            shell.call("lease-dnd", &["3600"]);
        },
        |text| text.contains("\"applied\":true"),
    );
}
