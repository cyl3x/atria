use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use nucleo_matcher::Utf32String;

use crate::exec::{self, Fields};

/// An installed application, from a desktop entry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Application {
    /// The desktop file id: the entry's path below `applications/` with `/` turned into `-`,
    /// such as `org.gnome.Nautilus.desktop`.
    pub id: String,
    /// `Name`, in the user's language where the entry has it.
    pub name: String,
    /// `GenericName`, such as "Web Browser"; empty without one.
    pub generic_name: String,
    /// `Comment`; empty without one.
    pub comment: String,
    /// `Icon`: a theme name or an absolute path; empty without one.
    pub icon: String,
    /// `StartupWMClass`, the app id its windows carry when it differs from the entry's name;
    /// empty without one.
    pub wm_class: String,
    /// Whether it runs in a terminal (`Terminal=true`).
    pub terminal: bool,
    /// `Categories`, such as `Utility` and `TextEditor`, in the entry's order.
    pub categories: Vec<String>,
    /// The extra things the entry offers (`Actions`), in the entry's order.
    pub actions: Vec<Action>,
    /// How often it was launched.
    pub launches: u32,
    /// When it was launched last, in seconds since the Unix epoch; 0 for never.
    pub last_launch: i64,
    /// `Exec`, as written.
    pub exec: String,
    /// `Path`: the working directory; empty for the caller's.
    pub directory: PathBuf,
    /// Where the desktop entry is, for the `%k` code.
    pub path: PathBuf,
    pub(crate) index: Index,
}

/// An action of an application: a second `Exec` the entry offers, such as "New Window".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    /// The action's identifier in the entry.
    pub id: String,
    /// Its `Name`, in the user's language where the entry has it.
    pub name: String,
    /// Its `Exec`, as written.
    pub exec: String,
}

/// What a search matches an application against, prepared once when the entry is read.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Index {
    pub(crate) name: Utf32String,
    pub(crate) generic_name: Utf32String,
    pub(crate) comment: Utf32String,
    /// The program `Exec` starts, without its directory.
    pub(crate) program: Utf32String,
    pub(crate) keywords: Vec<Utf32String>,
}

impl Application {
    /// Fills in what a search matches against.
    pub(crate) fn indexed(mut self, keywords: &[String]) -> Self {
        self.index = Index {
            name: Utf32String::from(self.name.as_str()),
            generic_name: Utf32String::from(self.generic_name.as_str()),
            comment: Utf32String::from(self.comment.as_str()),
            program: Utf32String::from(exec::program(&self.exec)),
            keywords: keywords
                .iter()
                .map(|keyword| Utf32String::from(keyword.as_str()))
                .collect(),
        };
        self
    }

    /// What to run for the entry (`action` empty) or one of its actions: the `Exec` line
    /// expanded and, for a terminal application, wrapped in the terminal's command. `None` for an
    /// action the entry doesn't have, or a line with no program. A terminal application looks for
    /// a terminal in `path`, which reads the file system.
    pub(crate) fn invocation(
        &self,
        action: &str,
        terminal: Option<&str>,
        path: &[PathBuf],
    ) -> Option<Invocation> {
        let line = if action.is_empty() {
            &self.exec
        } else {
            &self.actions.iter().find(|item| item.id == action)?.exec
        };
        let mut arguments = exec::expand(
            line,
            &Fields {
                name: &self.name,
                icon: &self.icon,
                path: &self.path,
            },
        );
        if arguments.is_empty() {
            return None;
        }
        if self.terminal {
            let mut wrapped = terminal_command(terminal, path);
            wrapped.append(&mut arguments);
            arguments = wrapped;
        }
        let mut arguments = arguments.into_iter();
        let program = arguments.next()?;
        Some(Invocation {
            program,
            arguments: arguments.collect(),
            directory: (!self.directory.as_os_str().is_empty()).then(|| self.directory.clone()),
        })
    }
}

/// The terminals tried when there is neither `$TERMINAL` nor `xdg-terminal-exec`, in order, each
/// with the words that make it run the command that follows: foot and kitty take it as plain
/// arguments, `wezterm start` and gnome-terminal after `--`, the others after `-e`.
const TERMINALS: [(&str, &[&str]); 8] = [
    ("foot", &[]),
    ("alacritty", &["-e"]),
    ("kitty", &[]),
    ("ghostty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("konsole", &["-e"]),
    ("gnome-terminal", &["--"]),
    ("xterm", &["-e"]),
];

/// How to run a command in a terminal: `$TERMINAL -e`, else `xdg-terminal-exec` (which takes the
/// command as its arguments) when it is in `path`, else the first of [`TERMINALS`] that is.
/// With none of them, `xdg-terminal-exec` all the same, so the launch fails and says which
/// program is missing. Blocking: it looks at the file system.
fn terminal_command(terminal: Option<&str>, path: &[PathBuf]) -> Vec<String> {
    let words: Vec<String> = terminal
        .map(|terminal| terminal.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    if !words.is_empty() {
        let mut command = words;
        command.push("-e".to_owned());
        return command;
    }
    let on_path = |program: &str| {
        path.iter().any(|directory| {
            directory
                .join(program)
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
    };
    if on_path("xdg-terminal-exec") {
        return vec!["xdg-terminal-exec".to_owned()];
    }
    let Some((program, takes)) = TERMINALS.iter().find(|(program, _)| on_path(program)) else {
        return vec!["xdg-terminal-exec".to_owned()];
    };
    std::iter::once(*program)
        .chain(takes.iter().copied())
        .map(str::to_owned)
        .collect()
}

/// A program to start, as an application's `Exec` line came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// The program, looked up in `PATH` unless it has a directory.
    pub program: String,
    /// Its arguments.
    pub arguments: Vec<String>,
    /// Its working directory, when the entry names one.
    pub directory: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn application(exec: &str, terminal: bool) -> Application {
        Application {
            id: "editor.desktop".to_owned(),
            name: "Editor".to_owned(),
            icon: "editor".to_owned(),
            terminal,
            exec: exec.to_owned(),
            actions: vec![Action {
                id: "new-window".to_owned(),
                name: "New Window".to_owned(),
                exec: "editor --new-window %U".to_owned(),
            }],
            path: PathBuf::from("/apps/editor.desktop"),
            ..Application::default()
        }
    }

    #[test]
    fn the_main_entry_and_an_action_have_their_own_command() {
        let editor = application("editor %f", false);
        assert_eq!(
            editor.invocation("", None, &[]),
            Some(Invocation {
                program: "editor".to_owned(),
                arguments: vec![],
                directory: None,
            })
        );
        assert_eq!(
            editor
                .invocation("new-window", None, &[])
                .map(|run| run.arguments),
            Some(vec!["--new-window".to_owned()])
        );
        assert_eq!(editor.invocation("missing", None, &[]), None);
    }

    #[test]
    fn a_terminal_application_runs_in_the_terminal() {
        let editor = application("editor -x", true);
        let run = |terminal| {
            editor.invocation("", terminal, &[]).map(|run| {
                std::iter::once(run.program)
                    .chain(run.arguments)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            run(Some("foot -a launcher")),
            Some(
                vec!["foot", "-a", "launcher", "-e", "editor", "-x"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            )
        );
        assert_eq!(
            run(None),
            Some(
                vec!["xdg-terminal-exec", "editor", "-x"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            )
        );
        assert_eq!(
            run(Some("  ")),
            Some(
                vec!["xdg-terminal-exec", "editor", "-x"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            )
        );
    }

    /// A directory with an executable file for each of `programs`.
    fn path_with(programs: &[&str]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        for program in programs {
            let file = directory.path().join(program);
            std::fs::write(&file, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        directory
    }

    #[test]
    fn without_a_terminal_set_xdg_terminal_exec_is_next_and_then_the_first_terminal_found() {
        let command = |programs: &[&str]| {
            let directory = path_with(programs);
            terminal_command(None, &[directory.path().to_owned()])
        };
        assert_eq!(
            command(&["alacritty", "xdg-terminal-exec"]),
            ["xdg-terminal-exec"]
        );
        assert_eq!(command(&["xterm", "alacritty"]), ["alacritty", "-e"]);
        assert_eq!(command(&["foot"]), ["foot"]);
        assert_eq!(command(&["kitty"]), ["kitty"]);
        assert_eq!(command(&["ghostty"]), ["ghostty", "-e"]);
        assert_eq!(command(&["wezterm"]), ["wezterm", "start", "--"]);
        assert_eq!(command(&["konsole"]), ["konsole", "-e"]);
        assert_eq!(command(&["gnome-terminal"]), ["gnome-terminal", "--"]);
        assert_eq!(command(&["xterm"]), ["xterm", "-e"]);
        assert_eq!(command(&[]), ["xdg-terminal-exec"]);
    }

    #[test]
    fn a_terminal_that_is_set_beats_every_terminal_on_the_path() {
        let directory = path_with(&["alacritty", "xdg-terminal-exec"]);
        assert_eq!(
            terminal_command(Some("foot"), &[directory.path().to_owned()]),
            ["foot", "-e"]
        );
    }

    #[test]
    fn a_terminal_application_runs_in_the_terminal_found_on_the_path() {
        let directory = path_with(&["alacritty"]);
        let run = application("editor -x", true)
            .invocation("", None, &[directory.path().to_owned()])
            .unwrap();
        assert_eq!(run.program, "alacritty");
        assert_eq!(run.arguments, ["-e", "editor", "-x"]);
    }

    #[test]
    fn the_working_directory_is_the_entrys_path() {
        let mut editor = application("editor", false);
        editor.directory = PathBuf::from("/work");
        assert_eq!(
            editor
                .invocation("", None, &[])
                .and_then(|run| run.directory),
            Some(PathBuf::from("/work"))
        );
    }

    #[test]
    fn a_line_without_a_program_runs_nothing() {
        assert_eq!(application("%f", false).invocation("", None, &[]), None);
    }

    #[test]
    fn only_an_executable_file_on_the_path_is_the_terminal_launcher() {
        let directory = tempfile::tempdir().unwrap();
        let path = vec![directory.path().to_owned()];
        let launcher = directory.path().join("xdg-terminal-exec");
        std::fs::write(&launcher, "").unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o644)).unwrap();
        let other = directory.path().join("foot");
        std::fs::write(&other, "").unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(terminal_command(None, &path), ["foot"]);
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(terminal_command(None, &path), ["xdg-terminal-exec"]);
    }
}
