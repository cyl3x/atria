//! The `atria` binary: a thin `main` over [`atria::Shell`] with the command line, the log
//! subscriber, and `atria msg`, `check`, `report`, `docs` and `completions`.

mod audit;
mod check_cli;
mod docs;
mod layout;
mod msg;
mod report;
mod stats_text;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use atria::{InputMethodPolicy, Renderer, Shell};
use atria_core::error_chain;
use atria_ipc as ipc;
use tracing::{error, info};

/// What an option with a value from a fixed list took: the value, or the text that isn't on the
/// list, which only a command that uses the option refuses. An empty value is the default.
#[derive(Clone, Debug)]
enum Choice<T> {
    Known(T),
    Unknown(String),
}

#[derive(Clone)]
struct Lenient<T: clap::ValueEnum + Clone + Send + Sync + 'static>(
    clap::builder::EnumValueParser<T>,
);

impl<T: clap::ValueEnum + Clone + Send + Sync + Default + 'static> clap::builder::TypedValueParser
    for Lenient<T>
{
    type Value = Choice<T>;

    fn parse_ref(
        &self,
        command: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<Choice<T>, clap::Error> {
        if value.is_empty() {
            return Ok(Choice::Known(T::default()));
        }
        Ok(self.0.parse_ref(command, arg, value).map_or_else(
            |_| Choice::Unknown(value.to_string_lossy().into_owned()),
            Choice::Known,
        ))
    }

    fn possible_values(
        &self,
    ) -> Option<Box<dyn Iterator<Item = clap::builder::PossibleValue> + '_>> {
        self.0.possible_values()
    }
}

fn lenient<T: clap::ValueEnum + Clone + Send + Sync + 'static>() -> Lenient<T> {
    Lenient(clap::builder::EnumValueParser::new())
}

/// The value of option `id` that `matches` hold for the command that uses it, or the refusal:
/// naming the variable when the value came from the environment, else the flag.
fn chosen<T: clap::ValueEnum + Clone>(
    choice: &Choice<T>,
    matches: &clap::ArgMatches,
    id: &str,
    variable: &str,
) -> Result<T, String> {
    let value = match choice {
        Choice::Known(known) => return Ok(known.clone()),
        Choice::Unknown(value) => value,
    };
    let names: Vec<String> = T::value_variants()
        .iter()
        .filter_map(clap::ValueEnum::to_possible_value)
        .map(|possible| possible.get_name().to_owned())
        .collect();
    let from_env = scope(matches).value_source(id) == Some(clap::parser::ValueSource::EnvVariable);
    Err(if from_env {
        format!("{variable}={value} isn't one of {}", names.join(", "))
    } else {
        format!(
            "invalid value '{value}' for '--{id}': one of {}",
            names.join(", ")
        )
    })
}

/// The matches of the subcommand that runs, or the top level's own.
fn scope(matches: &clap::ArgMatches) -> &clap::ArgMatches {
    matches.subcommand().map_or(matches, |(_, sub)| sub)
}

/// How the windows draw.
#[derive(Clone, Copy, Debug, Default, clap::ValueEnum)]
enum RendererArg {
    /// Slint's software renderer into `wl_shm` buffers
    #[default]
    Software,
    /// FemtoVG over EGL, software where EGL fails
    Gpu,
}

impl From<RendererArg> for Renderer {
    fn from(arg: RendererArg) -> Self {
        match arg {
            RendererArg::Software => Self::Software,
            RendererArg::Gpu => Self::Gpu,
        }
    }
}

/// Whether the shell may type into other clients' text fields.
#[derive(Clone, Copy, Debug, Default, clap::ValueEnum)]
enum InputMethodArg {
    /// Never
    #[default]
    Off,
    /// While a window places an `InputMethodKeyboard` and the seat has a touch device
    Touch,
    /// Whenever a window places an `InputMethodKeyboard`
    Always,
}

impl From<InputMethodArg> for InputMethodPolicy {
    fn from(arg: InputMethodArg) -> Self {
        match arg {
            InputMethodArg::Off => Self::Off,
            InputMethodArg::Touch => Self::Touch,
            InputMethodArg::Always => Self::Always,
        }
    }
}

/// The renderer, as `atria`, `check` and `report` take it.
#[derive(Debug, clap::Args)]
struct RendererOption {
    #[arg(
        id = "renderer",
        long = "renderer",
        value_name = "RENDERER",
        value_parser = lenient::<RendererArg>(),
        env = "ATRIA_RENDERER",
        hide_env_values = true,
        default_value = "software",
        help = "How the windows draw; with `gpu`, `check` skips the lints of what only the GPU renderer draws"
    )]
    value: Choice<RendererArg>,
}

impl RendererOption {
    fn get(&self, matches: &clap::ArgMatches) -> Result<Renderer, String> {
        chosen(&self.value, matches, "renderer", "ATRIA_RENDERER").map(Into::into)
    }
}

/// The input method policy, as `atria` takes it.
#[derive(Debug, clap::Args)]
struct InputMethodOption {
    #[arg(
        id = "input-method",
        long = "input-method",
        value_name = "METHOD",
        value_parser = lenient::<InputMethodArg>(),
        env = "ATRIA_INPUT_METHOD",
        hide_env_values = true,
        default_value = "off",
        help = "Whether the `InputMethod` global may read and write the text fields of other applications"
    )]
    value: Choice<InputMethodArg>,
}

impl InputMethodOption {
    fn get(&self, matches: &clap::ArgMatches) -> Result<InputMethodPolicy, String> {
        chosen(&self.value, matches, "input-method", "ATRIA_INPUT_METHOD").map(Into::into)
    }
}

/// Runs a shell config written in Slint, or sends a command to the running one.
///
/// Commands under `msg` ask the running shell; the others work without one.
#[derive(Debug, clap::Parser)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    after_help = "The log levels come from the environment variable RUST_LOG (default: info); see docs/guide/reference/environment.md."
)]
struct Args {
    #[arg(
        long,
        value_name = "DIR",
        help = "The config: shell.slint and what it imports \
                [default: $XDG_CONFIG_HOME/atria, or ~/.config/atria]"
    )]
    config: Option<PathBuf>,
    #[arg(
        long,
        help = "Reload when the config or settings.toml changes on disk \
                [default: off, reload with `atria msg reload`]"
    )]
    hot: bool,
    #[command(flatten)]
    renderer: RendererOption,
    #[command(flatten)]
    input_method: InputMethodOption,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    // long_about: clap would show Request's rustdoc, which describes the wire format, as the help
    #[command(
        about = "Send a command to the shell running on $WAYLAND_DISPLAY",
        long_about = None,
        after_help = msg::EXIT_CODES
    )]
    Msg {
        #[command(subcommand)]
        request: MsgCommand,
    },
    #[command(
        about = "Check a config without running it: it compiles, its settings fit, it has a window",
        long_about = None,
        after_help = check_cli::EXIT_CODES
    )]
    Check {
        #[arg(
            long,
            value_name = "DIR",
            help = "The config: shell.slint and what it imports \
                    [default: $XDG_CONFIG_HOME/atria, or ~/.config/atria]"
        )]
        config: Option<PathBuf>,
        #[arg(
            long,
            help = "Also print, on stdout: compile time, heap before and after, what was \
                    compiled, and what creating each window cost on the software renderer"
        )]
        stats: bool,
        #[arg(long, help = "Exit 1 on any warning, as on an error")]
        deny_warnings: bool,
        #[arg(
            long,
            value_enum,
            default_value = "human",
            help = "How to print what the check finds: human with the source lines, short one \
                    line each, json one document on stdout",
            long_help = "How to print what the check finds: human with the source lines, short one \
                    line each, json one document on stdout.\n\n\
                    The json is {\"version\": 1, \"diagnostics\": [...], \"stats\": ...}. \
                    `version` changes when a key is renamed, removed or changes type. A diagnostic \
                    has `level` (error or warning), `code` and `url` (a lint's rule and its page in \
                    the guide; null for anything else), `message`, `spans` and `children`. A span \
                    has an absolute `file_name`, `byte_start`, `byte_end`, `line_start`, \
                    `column_start`, `line_end` and `column_end` (null for a whole file), \
                    `is_primary` (the primary span comes first) and `label`. A child has `level` \
                    (note or help) and `message`. `stats` is null without --stats; its fields \
                    follow `atria msg stats --json` and change without a version bump. Paths in \
                    human and short are relative to the config directory."
        )]
        format: check_cli::Format,
        #[command(flatten)]
        renderer: RendererOption,
    },
    /// Print the facts for a bug report as Markdown: versions, session, config check, the running
    /// shell's state and recent warnings. Review it before sharing.
    Report {
        #[arg(
            long,
            value_name = "DIR",
            help = "The config: shell.slint and what it imports \
                    [default: $XDG_CONFIG_HOME/atria, or ~/.config/atria]"
        )]
        config: Option<PathBuf>,
        #[command(flatten)]
        renderer: RendererOption,
    },
    /// Write the generated reference pages (the `@atria` library, the command line, the lints) as Markdown,
    /// or the library's `.slint` files for an editor
    Docs {
        /// The directory to write the pages into, created when missing
        #[arg(long, value_name = "DIR", required_unless_present = "library")]
        out: Option<PathBuf>,
        /// The directory to write the library's `.slint` files into, `lib.slint` and
        /// `lists.slint` among them: an editor's `@atria` library path
        #[arg(long, value_name = "DIR")]
        library: Option<PathBuf>,
        /// The examples directory (`examples` of a checkout, `share/atria/examples` of the
        /// package), for the pages' "Shown in" lines
        #[arg(long, value_name = "DIR")]
        examples: Option<PathBuf>,
    },
    /// Print a completion script for a shell (static: subcommands and options, not handler names)
    Completions {
        /// The shell to complete for
        #[arg(value_enum)]
        shell: CompletionShell,
    },
}

/// The subcommands of `atria msg`: each sends an [`ipc::Request`], and some options shape the
/// printed answer.
#[derive(Clone, Debug, PartialEq, Eq, clap::Subcommand)]
enum MsgCommand {
    /// Reload the config and settings.toml.
    Reload,
    /// Quit the shell.
    Quit,
    /// Print the running shell's version and protocol number.
    Version,
    /// Show a window that starts hidden.
    Show {
        /// The window's layer-shell namespace.
        namespace: String,
        /// What the window reads as `Surface.argument`, such as the panel's tab.
        argument: Option<String>,
        /// Only the instance on this output, for a `per-output` window.
        #[arg(long)]
        output: Option<String>,
    },
    /// Hide a window that starts hidden.
    Hide {
        /// The window's layer-shell namespace.
        namespace: String,
        /// Only the instance on this output, for a `per-output` window.
        #[arg(long)]
        output: Option<String>,
    },
    /// Show a window that starts hidden if it's hidden, hide it otherwise.
    Toggle {
        /// The window's layer-shell namespace.
        namespace: String,
        /// Only the instance on this output, for a `per-output` window.
        #[arg(long)]
        output: Option<String>,
    },
    /// List the handlers and windows that start hidden the shell has.
    List {
        /// Print the answer as JSON.
        #[arg(long, conflicts_with = "names")]
        json: bool,
        /// Print the handler names, one per line.
        #[arg(long)]
        names: bool,
    },
    /// Print the shell's own numbers: memory, the config's cost, windows, services, caches.
    ///
    /// Costs nothing while nobody asks: the shell counts frames, updates and what each service
    /// spends as plain integers, and reads `/proc` and the allocator only for this request.
    Stats {
        /// Print the answer as JSON.
        #[arg(long, conflicts_with = "sample")]
        json: bool,
        /// Ask again every second, like `top`, until interrupted, with the services' costs per
        /// second since the last answer. With `--json`, one line each.
        #[arg(long, conflicts_with = "sample")]
        watch: bool,
        /// Audit the services: ask now and again after this many seconds, print each service's
        /// costs per minute over the interval and flag what is over the idle budgets (a recurring
        /// blocking job above 5 ms, many wakeups, CPU nothing shown explains, CPU no service
        /// owns). Leave the shell idle meanwhile.
        #[arg(long, value_name = "SECONDS", value_parser = seconds)]
        sample: Option<std::time::Duration>,
    },
    /// Print what each service is doing: its state and since when, restarts, the last error, what
    /// it waits for, and whether it runs and the loaded config imports it.
    ///
    /// One line per service, from what the shell already holds: nothing is measured.
    Status {
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print why the service behind a global runs or doesn't: which of the config's windows
    /// reference the global, what each shown window and `Logic` reads, asks and places of it,
    /// and which work items of the service run.
    ///
    /// From what the shell already holds: nothing is measured.
    Why {
        /// The global, as the config names it: `Network`.
        global: String,
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send an internal action of the service behind a global, one no window's callback sends.
    ///
    /// Arguments are text, converted to the action's parameter types.
    Action {
        /// The global, as the config names it: `Network`.
        global: String,
        /// The action's name, such as `reconnect`.
        action: String,
        /// Its arguments, passed as strings. Everything after the action counts, dashes included.
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARG"
        )]
        args: Vec<String>,
    },
    /// List the accessible elements of a window's Slint tree: for end-to-end tests and for
    /// debugging a selector. Needs a shell started with `ATRIA_TEST_MODE=1`.
    Elements {
        /// The windows' layer-shell namespace.
        namespace: String,
        /// Only the element whose `accessible-id` is exactly this.
        #[arg(long)]
        id: Option<String>,
        /// Only elements whose accessible label is exactly this.
        #[arg(long)]
        label: Option<String>,
        /// Only elements with this accessible role (`button`, `text`, `text-input`, `list-item`,
        /// …).
        #[arg(long)]
        role: Option<String>,
        /// Only the window on this output.
        #[arg(long)]
        output: Option<String>,
        /// Print the elements as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the element tree of the windows: every element's type, `id`, layout kind, geometry in
    /// logical units relative to the window's surface, and opacity, as the shell lays it out now.
    /// Works outside test mode. Typed text, text content and accessible values are left out;
    /// accessible labels are shown, and a label can carry data such as a notification's summary or
    /// a window's title: read the dump before sharing it.
    ///
    /// A layout's `alignment`, `padding` and `spacing` are compiled into the children's geometry:
    /// read them from the children's positions and the parent's layout kind.
    Tree {
        /// The windows' layer-shell namespace; every window when left out. A hidden window is
        /// listed without its elements.
        namespace: Option<String>,
        /// Only the window on this output.
        #[arg(long)]
        output: Option<String>,
        /// Print the tree as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the events the shell recorded after number SEQ: for end-to-end tests. Needs a shell
    /// started with `ATRIA_TEST_MODE=1`.
    TestEvents {
        /// The last number already seen; all events when 0.
        #[arg(long, default_value_t = 0)]
        after: u64,
        /// Print the events as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Call a handler: a public callback of the config's windows (see `list`).
    ///
    /// Arguments are text, converted to the handler's parameter types.
    ///
    /// A handler may answer later (a picker waits for the user): the command then waits for the
    /// answer, as long as it takes unless `--timeout` says otherwise, and Ctrl-C cancels it in
    /// the shell too.
    Call {
        /// Give up waiting for a deferred answer after this many seconds (exit code 3); wait
        /// without limit when left out. A handler that answers at once is limited to 5 s.
        #[arg(long, value_name = "SECONDS", value_parser = seconds)]
        timeout: Option<std::time::Duration>,
        /// The handler's name (see `atria msg list`).
        name: String,
        /// Its arguments, passed as strings. Everything after the name counts, dashes included.
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARG"
        )]
        args: Vec<String>,
    },
}

impl MsgCommand {
    /// The request that goes over the socket.
    fn request(&self) -> ipc::Request {
        match self.clone() {
            Self::Reload => ipc::Request::Reload,
            Self::Quit => ipc::Request::Quit,
            Self::Version => ipc::Request::Version,
            Self::Show {
                namespace,
                argument,
                output,
            } => ipc::Request::Show {
                namespace,
                argument: argument.unwrap_or_default(),
                output,
            },
            Self::Hide { namespace, output } => ipc::Request::Hide { namespace, output },
            Self::Toggle { namespace, output } => ipc::Request::Toggle { namespace, output },
            Self::List { .. } => ipc::Request::List,
            Self::Stats { .. } => ipc::Request::Stats,
            Self::Status { .. } => ipc::Request::Status,
            Self::Why { global, .. } => ipc::Request::Why { global },
            Self::Elements {
                namespace,
                id,
                label,
                role,
                output,
                ..
            } => ipc::Request::Elements {
                namespace,
                selector: ipc::Selector { id, label, role },
                output,
            },
            Self::Tree {
                namespace, output, ..
            } => ipc::Request::Tree { namespace, output },
            Self::TestEvents { after, .. } => ipc::Request::TestEvents { after },
            Self::Action {
                global,
                action,
                args,
            } => ipc::Request::Action {
                global,
                action,
                args,
            },
            Self::Call { name, args, .. } => ipc::Request::Call {
                name,
                args,
                wait: true,
            },
        }
    }
}

/// A positive number of seconds, whole or fractional, for `--timeout`.
fn seconds(text: &str) -> Result<std::time::Duration, String> {
    text.parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .and_then(|seconds| std::time::Duration::try_from_secs_f64(seconds).ok())
        .ok_or_else(|| format!("`{text}` is not a positive number of seconds"))
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum CompletionShell {
    Bash,
    Fish,
    Zsh,
}

/// The completion script of `atria` for `shell`.
fn completions(shell: CompletionShell) -> String {
    let shell = match shell {
        CompletionShell::Bash => clap_complete::Shell::Bash,
        CompletionShell::Fish => clap_complete::Shell::Fish,
        CompletionShell::Zsh => clap_complete::Shell::Zsh,
    };
    let mut script = Vec::new();
    clap_complete::generate(
        shell,
        &mut <Args as clap::CommandFactory>::command(),
        "atria",
        &mut script,
    );
    String::from_utf8_lossy(&script).into_owned()
}

/// Whether a command line that clap refused is one that left something out of `atria msg`:
/// then the running shell's list shows what fits.
fn lists_what_is_missing(kind: clap::error::ErrorKind) -> bool {
    use clap::error::ErrorKind;
    matches!(
        kind,
        ErrorKind::MissingRequiredArgument
            | ErrorKind::MissingSubcommand
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    )
}

fn parse() -> Result<(Args, clap::ArgMatches), clap::Error> {
    let matches = <Args as clap::CommandFactory>::command().try_get_matches()?;
    let args = <Args as clap::FromArgMatches>::from_arg_matches(&matches)?;
    Ok((args, matches))
}

/// Prints `message` as a usage error, exit code 2 as clap's are.
fn usage_error(message: &str) -> ExitCode {
    // a closed stderr has nobody left to tell
    let _closed = writeln!(std::io::stderr(), "error: {message}");
    ExitCode::from(2)
}

/// `atria docs`: writes the pages and the library files asked for.
fn docs_command(
    out: Option<PathBuf>,
    library: Option<PathBuf>,
    examples: Option<&Path>,
) -> ExitCode {
    let mut shell = Shell::builder();
    let written = out
        .as_deref()
        .map_or(Ok(()), |out| docs::write(out, &mut shell, examples))
        .and_then(|()| {
            library
                .as_deref()
                .map_or(Ok(()), |library| docs::write_library(library, &mut shell))
        });
    let out = out.or(library).unwrap_or_default();
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // a closed stderr has nobody left to tell
            let _closed = writeln!(
                std::io::stderr(),
                "error: writing {}: {error}",
                out.display()
            );
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    atria::configure_heap();
    if let Some(code) = atria::run_helper() {
        return code;
    }
    let (args, matches) = match parse() {
        Ok(parsed) => parsed,
        // --help and --version arrive here too, printed on stdout with a success code
        Err(error) => {
            let code = u8::try_from(error.exit_code()).map_or(ExitCode::FAILURE, ExitCode::from);
            if error.print().is_err() {
                return ExitCode::FAILURE;
            }
            let is_msg = std::env::args_os().nth(1).is_some_and(|arg| arg == "msg");
            if is_msg && lists_what_is_missing(error.kind()) {
                msg::print_live_list();
            }
            return code;
        }
    };
    match args.action {
        Some(Action::Msg { request }) => return msg::run(&request),
        Some(Action::Check {
            config,
            stats,
            deny_warnings,
            format,
            renderer,
        }) => {
            let renderer = match renderer.get(&matches) {
                Ok(renderer) => renderer,
                Err(message) => return usage_error(&message),
            };
            return check_cli::run(
                Shell::builder().renderer(renderer),
                config,
                stats,
                deny_warnings,
                format,
            );
        }
        Some(Action::Report { config, renderer }) => {
            let renderer = match renderer.get(&matches) {
                Ok(renderer) => renderer,
                Err(message) => return usage_error(&message),
            };
            return report::run(Shell::builder().renderer(renderer), config, renderer);
        }
        Some(Action::Docs {
            out,
            library,
            examples,
        }) => return docs_command(out, library, examples.as_deref()),
        Some(Action::Completions { shell }) => {
            return if std::io::stdout()
                .write_all(completions(shell).as_bytes())
                .is_ok()
            {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        None => {}
    }
    atria::logging::init();
    info!(version = env!("CARGO_PKG_VERSION"), "process start");
    let (renderer, input_method) =
        match (args.renderer.get(&matches), args.input_method.get(&matches)) {
            (Ok(renderer), Ok(input_method)) => (renderer, input_method),
            (Err(message), _) | (_, Err(message)) => return usage_error(&message),
        };
    let shell = Shell::builder()
        .hot_reload(args.hot)
        .renderer(renderer)
        .input_method(input_method);
    let ran = with_config(shell, args.config).and_then(Shell::run);
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(error = error_chain(&error), "atria stopped");
            ExitCode::FAILURE
        }
    }
}

/// `shell` reading its config from `config`, when given.
fn with_config(shell: atria::ShellBuilder, config: Option<PathBuf>) -> Result<Shell, atria::Error> {
    match config {
        Some(dir) => shell.config_dir(dir),
        None => shell,
    }
    .build()
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    #[test]
    fn a_completion_script_names_the_subcommands() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Fish,
            CompletionShell::Zsh,
        ] {
            let script = completions(shell);
            assert!(
                script.contains("msg") && script.contains("check"),
                "{shell:?}"
            );
        }
    }

    #[test]
    fn watching_the_config_is_opt_in() {
        let hot = |args: &[&str]| Args::try_parse_from(args).map(|args| args.hot);
        assert!(!hot(&["atria"]).unwrap());
        assert!(!hot(&["atria", "--config", "dir"]).unwrap());
        assert!(hot(&["atria", "--hot"]).unwrap());
        assert!(hot(&["atria", "--config", "dir", "--hot"]).unwrap());
        assert!(hot(&["atria", "--hot", "msg", "reload"]).is_err());
    }
}
