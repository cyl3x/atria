//! The Wayland sessions, from the desktop files in `wayland-sessions` directories, as display
//! managers read them (Desktop Entry Specification 1.5).

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tracing::{debug, warn};

use crate::state::{Session, SessionId};

const GROUP: &str = "[Desktop Entry]";
/// Field codes a launcher would replace with files, URLs, and the like; a session takes none.
const FIELD_CODES: &str = "fFuUdDnNickvm";

/// The sessions in `dirs`, by name. A file's id is its name without `.desktop`; one in an earlier
/// directory hides those of the same id in later ones, also when it's hidden itself. A file that
/// can't be read, has no `Name` or `Exec`, or is `Hidden` or `NoDisplay` is left out.
pub(crate) fn read(dirs: &[PathBuf]) -> Vec<Session> {
    let mut seen = HashSet::new();
    let mut sessions = Vec::new();
    for dir in dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                warn!(dir = %dir.display(), %error, "can't list sessions");
                continue;
            }
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "desktop")
            })
            .collect();
        files.sort();
        for path in files {
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            if let Some(session) = read_file(&path, id) {
                sessions.push(session);
            }
        }
    }
    sessions.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    sessions
}

fn read_file(path: &Path, id: &str) -> Option<Session> {
    let text = fs::read_to_string(path)
        .inspect_err(|error| warn!(file = %path.display(), %error, "can't read a session"))
        .ok()?;
    let session = parse(&text, id);
    if session.is_none() {
        debug!(file = %path.display(), "not a session to show");
    }
    session
}

/// The session a desktop file describes, `None` when it describes none to show.
fn parse(text: &str, id: &str) -> Option<Session> {
    let mut in_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut desktop_names = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == GROUP;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !in_entry {
            continue;
        }
        let value = unescape(value.trim());
        match key.trim() {
            "Name" => name = Some(value),
            "Exec" => exec = Some(command(&value)),
            "DesktopNames" => {
                desktop_names = value
                    .split(';')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "Hidden" | "NoDisplay" if value == "true" => return None,
            _ => {}
        }
    }
    let name = name.filter(|name| !name.is_empty())?;
    let command = exec.filter(|command| !command.is_empty())?;
    Some(Session {
        id: SessionId(id.to_owned()),
        name,
        command,
        desktop_names,
    })
}

/// A string value's escapes: `\s`, `\n`, `\t`, `\r`, and `\\`.
fn unescape(value: &str) -> String {
    let mut text = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            text.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => text.push(' '),
            Some('n') => text.push('\n'),
            Some('t') => text.push('\t'),
            Some('r') => text.push('\r'),
            Some(other) => {
                // `\\`, and the quoting escapes the Exec rules read later
                if other != '\\' {
                    text.push('\\');
                }
                text.push(other);
            }
            None => text.push('\\'),
        }
    }
    text
}

/// An unescaped `Exec` line without its field codes, for `sh -c`: the specification's quoting is a
/// subset of the shell's, so quoted arguments stay as they are.
fn command(exec: &str) -> String {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut is_word = false;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                word.push(c);
                is_word = true;
            }
            '\\' if quoted => {
                word.push(c);
                if let Some(escaped) = chars.next() {
                    word.push(escaped);
                }
            }
            ' ' | '\t' if !quoted => {
                if is_word {
                    words.push(std::mem::take(&mut word));
                    is_word = false;
                }
            }
            '%' if !quoted => match chars.next() {
                Some(code) if FIELD_CODES.contains(code) => {}
                Some('%') | None => {
                    word.push('%');
                    is_word = true;
                }
                Some(other) => {
                    word.push('%');
                    word.push(other);
                    is_word = true;
                }
            },
            _ => {
                word.push(c);
                is_word = true;
            }
        }
    }
    if is_word {
        words.push(word);
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn session(id: &str, name: &str, command: &str, desktop_names: &[&str]) -> Session {
        Session {
            id: SessionId(id.into()),
            name: name.into(),
            command: command.into(),
            desktop_names: desktop_names.iter().map(|&name| name.to_owned()).collect(),
        }
    }

    #[test]
    fn a_desktop_file_is_a_session() {
        let text = "\
# a comment
[Desktop Entry]
Name=Sway
Name[de]=Sway auf Deutsch
Comment=An i3-compatible Wayland compositor
Exec=sway --unsupported-gpu
Type=Application
DesktopNames=sway;wlroots;
";
        assert_eq!(
            parse(text, "sway"),
            Some(session(
                "sway",
                "Sway",
                "sway --unsupported-gpu",
                &["sway", "wlroots"]
            ))
        );
    }

    #[test]
    fn keys_of_other_groups_dont_count() {
        let text = "\
[Desktop Entry]
Name=Niri
Exec=niri-session
[Desktop Action Debug]
Name=Niri with debugging
Exec=niri --debug
";
        assert_eq!(
            parse(text, "niri"),
            Some(session("niri", "Niri", "niri-session", &[]))
        );
    }

    #[test]
    fn hidden_nameless_and_commandless_files_are_no_sessions() {
        for text in [
            "[Desktop Entry]\nName=Gone\nExec=gone\nHidden=true\n",
            "[Desktop Entry]\nName=Unlisted\nExec=unlisted\nNoDisplay=true\n",
            "[Desktop Entry]\nExec=nameless\n",
            "[Desktop Entry]\nName=Commandless\n",
            "[Desktop Entry]\nName=Only codes\nExec=%U %f\n",
            "Name=Groupless\nExec=groupless\n",
        ] {
            assert_eq!(parse(text, "x"), None, "{text}");
        }
    }

    #[test]
    fn field_codes_are_removed_and_quoting_stays_for_the_shell() {
        assert_eq!(command("steam -gamepadui %U"), "steam -gamepadui");
        assert_eq!(command("app --file=%f --icon %i"), "app --file= --icon");
        assert_eq!(command("app 100%% %c"), "app 100%");
        assert_eq!(
            command(r#"sh -c "exec sway  --config \"$HOME/sway\" %f""#),
            r#"sh -c "exec sway  --config \"$HOME/sway\" %f""#
        );
        assert_eq!(command(r#"run """#), r#"run """#);
        assert_eq!(command("  spaced\tout  "), "spaced out");
    }

    #[test]
    fn string_escapes_are_read_before_the_exec_rules() {
        assert_eq!(unescape(r"a\sb\tc\\d"), "a b\tc\\d");
        assert_eq!(unescape(r#"\"quoted\""#), r#"\"quoted\""#);
        assert_eq!(
            parse(
                "[Desktop Entry]\nName=Odd\\sname\nExec=run \"a\\\\\\\\b\"\n",
                "odd"
            )
            .map(|session| (session.name, session.command)),
            Some(("Odd name".into(), r#"run "a\\b""#.into()))
        );
    }

    #[test]
    fn earlier_directories_win_and_sessions_are_ordered_by_name() {
        let first = TempDir::new().unwrap();
        let second = TempDir::new().unwrap();
        let write = |dir: &TempDir, file: &str, text: &str| {
            fs::write(dir.path().join(file), text).unwrap();
        };
        write(
            &first,
            "sway.desktop",
            "[Desktop Entry]\nName=sway\nExec=sway-mine\n",
        );
        write(
            &first,
            "gnome.desktop",
            "[Desktop Entry]\nName=GNOME\nExec=gnome\nHidden=true\n",
        );
        write(
            &first,
            "notes.txt",
            "[Desktop Entry]\nName=Notes\nExec=notes\n",
        );
        write(
            &second,
            "sway.desktop",
            "[Desktop Entry]\nName=Sway\nExec=sway\n",
        );
        write(
            &second,
            "gnome.desktop",
            "[Desktop Entry]\nName=GNOME\nExec=gnome\n",
        );
        write(
            &second,
            "Hyprland.desktop",
            "[Desktop Entry]\nName=Hyprland\nExec=Hyprland\n",
        );
        let missing = first.path().join("missing");

        let sessions = read(&[missing, first.path().to_owned(), second.path().to_owned()]);
        assert_eq!(
            sessions,
            [
                session("Hyprland", "Hyprland", "Hyprland", &[]),
                session("sway", "sway", "sway-mine", &[]),
            ]
        );
    }

    #[test]
    fn a_flag_that_is_false_hides_nothing() {
        let text = "[Desktop Entry]\nName=Shown\nExec=shown\nHidden=false\nNoDisplay=false\n";
        assert_eq!(parse(text, "x"), Some(session("x", "Shown", "shown", &[])));
    }

    #[test]
    fn a_backslash_escapes_only_inside_quotes() {
        assert_eq!(command(r#"say "a \" %f \" b" %f"#), r#"say "a \" %f \" b""#);
        assert_eq!(command(r"a\%f"), r"a\");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_desktop_file_of_any_text_never_panics(text in "\\PC{0,400}", id in "\\PC{0,10}") {
            drop(parse(&text, &id));
        }

        #[test]
        fn a_desktop_file_of_any_lines_never_panics(
            lines in proptest::collection::vec("(\\[[A-Za-z ]{0,20}\\]?|[A-Za-z]{0,12}=\\PC{0,30}|#\\PC{0,10})", 0..12),
        ) {
            let text = lines.join("\n");
            drop(parse(&text, "id"));
        }

        #[test]
        fn escapes_and_exec_lines_of_any_text_never_panic(text in "\\PC{0,80}") {
            drop(unescape(&text));
            drop(command(&text));
        }

        #[test]
        fn a_session_has_a_name_and_a_command(name in "[A-Za-z]{1,10}", exec in "[a-z]{1,10}") {
            let file = format!("[Desktop Entry]\nName={name}\nExec={exec}\n");
            let session = parse(&file, "s").unwrap();
            prop_assert_eq!(session.name, name);
            prop_assert_eq!(session.command, exec);
        }
    }
}
