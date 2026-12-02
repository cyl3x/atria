//! `atria docs`: writes the generated reference, the pages that come from the program itself:
//! the library's (from the `.slint` files), the command line's (from the clap definitions) and
//! the lints'.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use atria::{Page, ShellBuilder};
use clap::CommandFactory;

use crate::Args;

/// Writes every generated page under `out`, creating directories and replacing files. It removes
/// none.
pub(crate) fn write(
    out: &Path,
    shell: &mut ShellBuilder,
    examples: Option<&Path>,
) -> io::Result<()> {
    for page in pages(shell, examples) {
        let path = out.join(&page.path);
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)?;
        }
        fs::write(path, page.markdown)?;
    }
    Ok(())
}

/// Writes every file of the `@atria` library under `dir`, creating it and replacing files.
pub(crate) fn write_library(dir: &Path, shell: &mut ShellBuilder) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    for (path, source) in shell.library_files() {
        fs::write(dir.join(path), source)?;
    }
    Ok(())
}

/// The library's pages, the command line's and the lints'.
pub(crate) fn pages(shell: &mut ShellBuilder, examples: Option<&Path>) -> Vec<Page> {
    let mut pages = shell.library_reference(examples);
    pages.push(Page {
        path: "cli.md".into(),
        markdown: cli_reference(),
    });
    pages.push(atria::lint_reference());
    pages
}

const STABILITY: &str = "
## Stability

From 1.0 on, a change to what is stable is a major version.

- **Stable:** `--config` and `--hot`, and `atria msg` with `reload`, `quit`, `version`, `show`, `hide`, `toggle`, `list` (with `--json` and `--names`), `status` (with `--json`) and `call` (with `--timeout`), with the exit codes 0 to 3 listed under `atria msg`. Their output on stdout is for scripts; what goes to stderr is for people.
- **Not promised:** `atria msg stats` and `atria msg why` and their JSON, `atria msg tree`, `atria msg elements` (test mode), `atria docs`, `atria report`, and the output of `check`.
- **The protocol** behind `msg`, with its error codes, is on [the IPC page](ipc.md).
";

const BINDINGS: &str = "
## Key bindings: `nop atria …`

On sway, `bindsym … nop atria WORDS` hands `WORDS` to the shell without starting a process. The words are those of `atria msg`, split at whitespace (no quoting: an argument can't contain a space; `--output NAME` or `--output=NAME` may stand anywhere after `show`, `hide` or `toggle`, and `msg`'s other options aren't taken):

| Words | Does |
|---|---|
| `reload` | Reloads the config and `settings.toml`. |
| `quit` | Quits the shell. |
| `show NAMESPACE [ARGUMENT] [--output NAME]` | Shows a window that starts hidden, handing it the argument as `Surface.argument`; with `--output`, the instance of a per-output window on that output. |
| `hide NAMESPACE [--output NAME]` | Hides it, or the instance on that output. |
| `toggle NAMESPACE [--output NAME]` | Shows it if hidden, hides it otherwise, or does that to the instance on that output. |
| `call NAME [ARG…]` | Calls the handler `NAME` with the arguments as strings. The call doesn't wait: a handler that defers its answer (`Ipc.defer`) is not waited for. |

`list`, `stats` and `status` are accepted and answer nothing a binding can see. A line that is none of these is logged and ignored, as is a request that fails (an unknown window or handler): there is no one to tell. `atria msg` works on every compositor, and these words are stable like `msg`'s.

";

/// `--help` of the command and of every subcommand, one section each, and the help of
/// `pinentry-atria`.
fn cli_reference() -> String {
    let mut command = Args::command().term_width(80);
    command.build();
    let mut page = String::from(
        "# Command line\n\nGenerated from the command's definition: the `--help` of `atria` and of each \
         subcommand, in the order the program lists them, and the help of `pinentry-atria`.\n",
    );
    page.push_str(STABILITY);
    page.push_str(BINDINGS);
    section(&command, 2, &mut page);
    let _infallible = write!(
        page,
        "\n## `pinentry-atria`\n\nThe separate pinentry program for gpg-agent \
         ([the passphrase dialog how-to](../how-to/pinentry.md)).\n\n```text\n{}\n```\n",
        atria_pinentry::program::USAGE.trim_end()
    );
    page
}

fn section(command: &clap::Command, depth: usize, page: &mut String) {
    let help = command.clone().render_long_help();
    let _infallible = write!(
        page,
        "\n{} `{}`\n\n```text\n{}\n```\n",
        "#".repeat(depth),
        command.get_bin_name().unwrap_or(command.get_name()),
        help.to_string().trim_end()
    );
    for subcommand in command
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help" && !sub.is_hide_set())
    {
        section(subcommand, depth + 1, page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs docs/guide/reference/cli.md"]
    fn the_committed_cli_page_is_what_clap_generates() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide/reference/cli.md");
        let generated = cli_reference();
        if std::env::var_os("ATRIA_TEST_BLESS").is_some() {
            fs::write(&path, &generated).unwrap();
        }
        assert!(
            fs::read_to_string(&path).is_ok_and(|committed| committed == generated),
            "{} is out of date: run tools/update-reference.sh",
            path.display()
        );
    }

    #[test]
    #[ignore = "needs docs/guide/reference/lints.md"]
    fn the_committed_lints_page_is_what_the_rules_generate() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide/reference/lints.md");
        let generated = atria::lint_reference().markdown;
        if std::env::var_os("ATRIA_TEST_BLESS").is_some() {
            fs::write(&path, &generated).unwrap();
        }
        assert!(
            fs::read_to_string(&path).is_ok_and(|committed| committed == generated),
            "{} is out of date: run tools/update-reference.sh",
            path.display()
        );
    }

    #[test]
    fn the_cli_page_has_the_pinentry_programs_help() {
        assert!(cli_reference().contains(atria_pinentry::program::USAGE.trim_end()));
    }

    #[test]
    fn the_cli_page_has_every_msg_subcommand() {
        let page = cli_reference();
        for command in ["reload", "status", "why", "call", "action"] {
            assert!(
                page.contains(&format!("`atria msg {command}`")),
                "{command}"
            );
        }
    }

    #[test]
    fn docs_writes_the_library_and_the_cli_pages() {
        let out = tempfile::tempdir().unwrap();
        write(out.path(), &mut atria::Shell::builder(), None).unwrap();
        assert!(out.path().join("library/events.md").is_file());
        assert!(out.path().join("cli.md").is_file());
        assert!(out.path().join("library/Network.md").is_file());
        assert!(out.path().join("library/README.md").is_file());
        // the services that serve `Compositor` are part of the library whatever the session
        assert!(out.path().join("library/Compositor.md").is_file());
        assert!(out.path().join("library/Capture.md").is_file());
    }

    #[test]
    fn the_library_directory_has_the_generated_files_an_editor_imports() {
        let out = tempfile::tempdir().unwrap();
        let dir = out.path().join("ui");
        write_library(&dir, &mut atria::Shell::builder()).unwrap();
        let entry = fs::read_to_string(dir.join("lib.slint")).unwrap();
        assert!(entry.contains("LayerWindow"), "{entry}");
        assert!(dir.join("lists.slint").is_file());
        assert!(dir.join("audio.slint").is_file());
        assert!(dir.join("window.slint").is_file());
        assert!(dir.join("compositor.slint").is_file());
        assert!(dir.join("capture.slint").is_file());
        assert!(dir.join("sway.slint").is_file());
        // a service's names come from its own file, and its row types have `Lists` callbacks
        let lists = fs::read_to_string(dir.join("lists.slint")).unwrap();
        assert!(lists.contains("filter-compositor-window"));
        assert!(lists.contains("filter-capture-window"));
        let compositor = fs::read_to_string(dir.join("compositor.slint")).unwrap();
        assert!(compositor.contains("export global Compositor"));
        let capture = fs::read_to_string(dir.join("capture.slint")).unwrap();
        assert!(capture.contains("export global Capture"));
    }
}
