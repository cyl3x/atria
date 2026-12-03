//! `atria msg`: sends one request to the shell on `$WAYLAND_DISPLAY` and prints the answer on
//! stdout, or the error on stderr. Plain blocking I/O: no Wayland, Slint, services thread or log
//! subscriber.
//!
//! Exit codes: 0 done, 1 the shell refused, 2 a wrong command line (clap), 3 no shell reachable
//! or no answer in time.

use std::fmt::{Display, Write as _};
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use atria_core::error_chain;
use atria_ipc::{self as ipc, Error, ErrorCode, Instances, Listing, Request, Response};

use crate::MsgCommand;
use crate::layout::{Align, Report};

/// Exit code: the shell answered with an error.
const REFUSED: u8 = 1;
/// Exit code: no shell reachable, or no answer in time.
const UNREACHABLE: u8 = 3;

/// The command a hint names to look at the shell's unit.
const STATUS_HINT: &str = "systemctl --user status atria";

/// The exit codes, for `--help`.
pub(crate) const EXIT_CODES: &str = "\
Exit codes:
  0  done
  1  the shell refused: unknown name, wrong arguments, a handler that failed
  2  wrong command line
  3  no shell reachable, or no answer within 5 s";

/// What goes to stderr when a request fails, and the exit code: the first line is the error, the
/// others hints.
#[derive(Debug, PartialEq, Eq)]
struct Failure {
    lines: Vec<String>,
    code: u8,
}

impl Failure {
    fn new(code: u8, message: impl Display) -> Self {
        Self {
            lines: vec![format!("error: {message}")],
            code,
        }
    }

    fn hint(mut self, hint: impl Display) -> Self {
        self.lines.push(format!("  hint: {hint}"));
        self
    }
}

/// What a done request carries: [`Response::Ok`]'s fields.
#[derive(Debug, Default)]
struct Answer {
    value: Option<String>,
    listing: Option<Listing>,
    stats: Option<Box<ipc::Stats>>,
    services: Vec<ipc::Service>,
    protocol: Option<u32>,
    why: Option<Box<ipc::Why>>,
    elements: Vec<ipc::Element>,
    tree: Option<Box<ipc::Tree>>,
}

/// The answer in `sent`, or the exit code once its failure is printed. The client waits past a
/// [`Response::Pending`] itself, so one never arrives here; it would carry nothing.
fn answered(sent: Result<Response, Error>) -> Result<Answer, ExitCode> {
    match sent {
        Ok(Response::Ok {
            value,
            listing,
            stats,
            services,
            protocol,
            why,
            elements,
            tree,
        }) => Ok(Answer {
            value,
            listing,
            stats,
            services,
            protocol,
            why,
            elements,
            tree,
        }),
        Ok(Response::Pending) => Ok(Answer::default()),
        Ok(Response::Error {
            code,
            message,
            hints,
        }) => Err(report(&refused(code, message, hints))),
        Err(error) => Err(report(&unreachable(
            &error,
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        ))),
    }
}

/// Sends `request` and prints the response. Fails when the shell answers with an error or can't
/// be reached.
pub(crate) fn run(command: &MsgCommand) -> ExitCode {
    let request = command.request();
    if let MsgCommand::Stats {
        json,
        watch,
        sample,
    } = command
    {
        return stats(&request, *json, *watch, *sample);
    }
    let sent = match command {
        MsgCommand::Call { timeout, .. } => ipc::send_waiting(&request, *timeout),
        _ => ipc::send(&request),
    };
    let answer = match answered(sent) {
        Ok(answer) => answer,
        Err(code) => return code,
    };
    let text = match command {
        MsgCommand::Version => answer
            .value
            .map(|version| version_line(&version, answer.protocol)),
        MsgCommand::Status { json } => Some(if *json {
            serde_json::to_string(&answer.services).unwrap_or_default()
        } else {
            crate::stats_text::render_status(&answer.services)
        }),
        MsgCommand::Why { json, .. } => match answer.why {
            Some(why) if *json => Some(serde_json::to_string(&why).unwrap_or_default()),
            Some(why) => Some(crate::stats_text::render_why(
                &why,
                crate::layout::styled(&std::io::stdout()),
            )),
            None => return report(&Failure::new(REFUSED, "the shell answered without a why")),
        },
        MsgCommand::Elements { json, .. } => Some(if *json {
            serde_json::to_string(&answer.elements).unwrap_or_default()
        } else {
            elements_table(&answer.elements)
        }),
        MsgCommand::Tree { json, .. } => match answer.tree {
            Some(tree) if *json => Some(serde_json::to_string(&tree).unwrap_or_default()),
            Some(tree) => Some(tree_text(&tree)),
            None => return report(&Failure::new(REFUSED, "the shell answered without a tree")),
        },
        MsgCommand::TestEvents { json, .. } => answer.value.map(|value| {
            if *json {
                value
            } else {
                test_events_lines(&value)
            }
        }),
        MsgCommand::List { json, names } => answer.listing.map(|listing| {
            if *json {
                serde_json::to_string(&listing).unwrap_or_default()
            } else if *names {
                self::names(&listing)
            } else {
                render(&listing)
            }
        }),
        _ => answer.listing.as_ref().map(render).or(answer.value),
    };
    match text {
        Some(text) => print(std::io::stdout(), text, ExitCode::SUCCESS),
        None => ExitCode::SUCCESS,
    }
}

/// One line for each event: its number, name and fields; the number lost first, when there is one.
fn test_events_lines(value: &str) -> String {
    let Ok(events) = serde_json::from_str::<ipc::TestEvents>(value) else {
        return value.to_owned();
    };
    let lost = (events.lost > 0).then(|| format!("lost {}", events.lost));
    let lines = events.events.iter().map(|event| {
        let head = format!("{} {}", event.seq, event.event);
        let fields = event
            .fields
            .iter()
            .map(|(name, field)| format!("{name}={field}"));
        std::iter::once(head)
            .chain(fields)
            .collect::<Vec<_>>()
            .join(" ")
    });
    lost.into_iter().chain(lines).collect::<Vec<_>>().join("\n")
}

/// One line for each element: role, label with the `#id` when it has one, value and geometry
/// (`x,y WxH`, logical), with the output for a per-output window.
fn elements_table(elements: &[ipc::Element]) -> String {
    let rows: Vec<[String; 4]> = elements
        .iter()
        .map(|element| {
            let mut label = element.label.clone();
            if !element.id.is_empty() {
                let _infallible = write!(label, " #{}", element.id);
            }
            if let Some(output) = &element.output {
                let _infallible = write!(label, " @{output}");
            }
            let label = label.trim_start().to_owned();
            [
                element.role.clone(),
                label,
                element.value.clone(),
                format!(
                    "{:.0},{:.0} {:.0}x{:.0}",
                    element.x, element.y, element.width, element.height
                ),
            ]
        })
        .collect();
    let width = |column: usize| {
        rows.iter()
            .filter_map(|row| row.get(column))
            .map(|cell| cell.chars().count())
            .max()
            .unwrap_or(0)
    };
    let (roles, labels, values) = (width(0), width(1), width(2));
    let mut text = String::new();
    for [role, label, value, geometry] in &rows {
        let _infallible = writeln!(
            text,
            "{role:roles$}  {label:labels$}  {value:values$}  {geometry}"
        );
    }
    text.trim_end().to_owned()
}

/// A number with at most two decimals: `12`, `4.5`.
fn number(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Each window as a heading, then its elements one per line, two spaces of indent for each level:
/// type, `#id`, role and label, then `x,y W×H`.
fn tree_text(tree: &ipc::Tree) -> String {
    fn element(text: &mut String, node: &ipc::TreeNode, depth: usize) {
        let _infallible = write!(text, "{:depth$}{}", "", node.type_name, depth = depth * 2);
        if !node.id.is_empty() {
            let _infallible = write!(text, " #{}", node.id);
        }
        if let Some(layout) = &node.layout
            && !node.type_name.to_lowercase().starts_with(layout.as_str())
        {
            let _infallible = write!(text, " [{layout}]");
        }
        if !node.role.is_empty() {
            let _infallible = write!(text, " {}", node.role);
            if !node.label.is_empty() {
                let _infallible = write!(text, " {:?}", node.label);
            }
        }
        let _infallible = write!(
            text,
            "  {},{} {}\u{d7}{}",
            number(node.x),
            number(node.y),
            number(node.width),
            number(node.height)
        );
        if !node.visible {
            text.push_str(" hidden");
        }
        if (node.opacity - 1.0).abs() > f64::EPSILON {
            let _infallible = write!(text, " opacity {}", number(node.opacity));
        }
        if node.truncated {
            text.push_str(" \u{2026}");
        }
        text.push('\n');
        for child in &node.children {
            element(text, child, depth + 1);
        }
    }
    let mut text = String::new();
    for window in &tree.windows {
        text.push_str(&window.namespace);
        if let Some(output) = &window.output {
            let _infallible = write!(text, " @{output}");
        }
        match &window.root {
            Some(root) => {
                text.push('\n');
                element(&mut text, root, 1);
            }
            None => text.push_str(if window.shown {
                " (no elements)\n"
            } else {
                " (hidden)\n"
            }),
        }
    }
    text.trim_end().to_owned()
}

/// `0.1.0 (protocol 1)`.
pub(crate) fn version_line(version: &str, protocol: Option<u32>) -> String {
    match protocol {
        Some(protocol) => format!("{version} (protocol {protocol})"),
        None => version.to_owned(),
    }
}

/// One `stats` answer, or what to report instead.
fn ask(request: &Request) -> Result<ipc::Stats, ExitCode> {
    match answered(ipc::send(request))?.stats {
        Some(stats) => Ok(*stats),
        None => Err(report(&Failure::new(
            REFUSED,
            "the shell answered without stats",
        ))),
    }
}

/// Asks for the shell's stats and prints them: once, or with `watch` every second until
/// interrupted, redrawing in place on a terminal; as JSON, one line each. With `sample`, asks
/// twice, that many seconds apart, and prints the audit of the difference.
fn stats(request: &Request, json: bool, watch: bool, sample: Option<Duration>) -> ExitCode {
    use std::io::IsTerminal;
    if let Some(interval) = sample {
        let before = match ask(request) {
            Ok(stats) => stats,
            Err(code) => return code,
        };
        wait(interval);
        let after = match ask(request) {
            Ok(stats) => stats,
            Err(code) => return code,
        };
        let text = crate::audit::Rates::between(&before, &after)
            .audit(crate::layout::styled(&std::io::stdout()));
        return print(std::io::stdout(), text, ExitCode::SUCCESS);
    }
    let redraw = watch && !json && std::io::stdout().is_terminal();
    let styled = crate::layout::styled(&std::io::stdout());
    let mut previous: Option<ipc::Stats> = None;
    loop {
        let stats = match ask(request) {
            Ok(stats) => stats,
            Err(code) => return code,
        };
        let text = if json {
            serde_json::to_string(&stats).unwrap_or_default()
        } else {
            let mut text = crate::stats_text::render(&stats, styled);
            if let Some(previous) = &previous {
                text.push_str("\n\n");
                text.push_str(
                    &crate::audit::Rates::between(previous, &stats)
                        .render(crate::audit::Per::Second, styled),
                );
            }
            text
        };
        previous = Some(stats);
        let text = match (redraw, watch && !json) {
            // home, then clear to the end of the screen
            (true, _) => format!("\x1b[H\x1b[J{text}"),
            (false, true) => format!("{text}\n"),
            (false, false) => text,
        };
        let printed = print(std::io::stdout(), text, ExitCode::SUCCESS);
        if !watch || printed != ExitCode::SUCCESS {
            return printed;
        }
        wait(Duration::from_secs(1));
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the CLI has no event loop; it waits on its own thread between two requests"
)]
fn wait(interval: Duration) {
    std::thread::sleep(interval);
}

/// After a usage error of `atria msg …`: the shell's list, when one runs, so the right name
/// is at hand. Prints nothing when it doesn't.
pub(crate) fn print_live_list() {
    if let Ok(Response::Ok {
        listing: Some(listing),
        ..
    }) = ipc::send(&Request::List)
    {
        // a closed stderr has nobody left to help
        let _closed = writeln!(std::io::stderr(), "\n{}", render(&listing));
    }
}

fn refused(code: ErrorCode, message: String, hints: Vec<String>) -> Failure {
    if code == ErrorCode::UnknownCommand {
        return Failure::new(
            REFUSED,
            "the running shell is older than this atria and doesn't know this command",
        )
        .hint("restart the shell to run the new version: systemctl --user restart atria");
    }
    hints
        .into_iter()
        .fold(Failure::new(REFUSED, message), Failure::hint)
}

/// `display_set`: whether `WAYLAND_DISPLAY` is set, which decides how the hint names it.
fn unreachable(error: &Error, display_set: bool) -> Failure {
    match error {
        Error::NotRunning { display, socket } => {
            let named = if display_set {
                format!("$WAYLAND_DISPLAY ({display})")
            } else {
                format!("{display} ($WAYLAND_DISPLAY is not set)")
            };
            Failure::new(UNREACHABLE, format!("no shell is running on {named}"))
                .hint(format!("nothing listens on {}", socket.display()))
                .hint(STATUS_HINT)
        }
        Error::TimedOut { after } => Failure::new(
            UNREACHABLE,
            format!("the shell didn't answer within {} s", after.as_secs_f64()),
        )
        .hint("it may be busy or stuck")
        .hint(STATUS_HINT),
        Error::Malformed { .. } => Failure::new(REFUSED, error_chain(error)),
        _ => Failure::new(UNREACHABLE, error_chain(error)).hint(STATUS_HINT),
    }
}

fn report(failure: &Failure) -> ExitCode {
    let mut stderr = std::io::stderr();
    let written = failure
        .lines
        .iter()
        .try_for_each(|line| writeln!(stderr, "{line}"));
    if written.is_ok() {
        ExitCode::from(failure.code)
    } else {
        ExitCode::from(REFUSED)
    }
}

/// The listing as text for a person: handlers with their signatures, then windows, aligned.
/// Never styled: it goes to stderr after a usage error too.
fn render(listing: &Listing) -> String {
    let handlers: Vec<[String; 3]> = listing
        .handlers
        .iter()
        .map(|handler| {
            [
                handler.usage(),
                handler
                    .returns
                    .as_ref()
                    .map_or_else(String::new, |ty| format!("-> {ty}")),
                handler.window.clone(),
            ]
        })
        .collect();
    let windows: Vec<[String; 5]> = listing
        .windows
        .iter()
        .map(|window| {
            [
                window.namespace.clone(),
                match window.instances {
                    Instances::Single => "single".into(),
                    Instances::PerOutput => "per-output".into(),
                },
                if window.shown { "shown" } else { "hidden" }.into(),
                window.outputs.join(", "),
                window
                    .title
                    .as_ref()
                    .map_or_else(String::new, |title| format!("{title:?}")),
            ]
        })
        .collect();
    let mut report = Report::new(false);
    report.section("Handlers (atria msg call NAME [ARG...])", "");
    report.table(None, [Align::Left; 3], &handlers);
    report.section("Windows (atria msg show|hide|toggle NAMESPACE)", "");
    report.table(None, [Align::Left; 5], &windows);
    report.finish()
}

/// The handler names, sorted and without repeats, one per line.
fn names(listing: &Listing) -> String {
    let mut names: Vec<&str> = listing
        .handlers
        .iter()
        .map(|handler| handler.name.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    names.join("\n")
}

/// Writes `line` to `out` and returns `code`, or a failure when writing fails. Not `println!`,
/// which panics when stdout is closed.
pub(crate) fn print(mut out: impl Write, line: impl Display, code: ExitCode) -> ExitCode {
    if writeln!(out, "{line}").is_ok() {
        code
    } else {
        ExitCode::from(REFUSED)
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use atria_ipc::{Handler, Parameter, Window};
    use clap::{CommandFactory, Parser};

    use crate::{Action, Args, MsgCommand};

    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("atria").chain(args.iter().copied()))
    }

    fn request(args: &[&str]) -> Request {
        command(args).request()
    }

    fn command(args: &[&str]) -> MsgCommand {
        match parse(args).unwrap().action {
            Some(Action::Msg { request }) => request,
            _ => panic!("no msg in {args:?}"),
        }
    }

    fn listing() -> Listing {
        let handler =
            |name: &str, parameters: &[(Option<&str>, &str)], returns: Option<&str>| Handler {
                name: name.into(),
                parameters: parameters
                    .iter()
                    .map(|(name, ty)| Parameter {
                        name: name.map(String::from),
                        ty: (*ty).into(),
                    })
                    .collect(),
                returns: returns.map(String::from),
                window: "Trigger".into(),
            };
        Listing {
            handlers: vec![
                handler("volume-set", &[(Some("level"), "float")], None),
                handler("greet", &[(None, "string")], Some("string")),
                handler("toggle-panel", &[], None),
                handler("greet", &[], None),
            ],
            windows: vec![
                Window {
                    namespace: "panel".into(),
                    instances: Instances::Single,
                    shown: true,
                    outputs: vec![],
                    title: Some("Settings".into()),
                },
                Window {
                    namespace: "osd".into(),
                    instances: Instances::PerOutput,
                    shown: false,
                    outputs: vec!["eDP-1".into(), "DP-2".into()],
                    title: None,
                },
            ],
        }
    }

    #[test]
    fn the_command_line_is_consistent() {
        Args::command().debug_assert();
    }

    #[test]
    fn msg_parses_into_requests() {
        assert_eq!(request(&["msg", "reload"]), Request::Reload);
        assert_eq!(request(&["msg", "quit"]), Request::Quit);
        assert_eq!(
            request(&["msg", "toggle", "switcher"]),
            Request::Toggle {
                namespace: "switcher".into(),
                output: None,
            }
        );
        assert_eq!(
            request(&["msg", "show", "panel", "--output", "DP-1"]),
            Request::Show {
                namespace: "panel".into(),
                argument: String::new(),
                output: Some("DP-1".into()),
            }
        );
        assert_eq!(
            request(&["msg", "call", "x", "a", "b"]),
            Request::Call {
                name: "x".into(),
                args: vec!["a".into(), "b".into()],
                wait: true,
            }
        );
        assert_eq!(
            request(&["msg", "call", "x"]),
            Request::Call {
                name: "x".into(),
                args: vec![],
                wait: true,
            }
        );
        assert_eq!(request(&["msg", "list"]), Request::List);
        assert_eq!(
            request(&["msg", "why", "Network"]),
            Request::Why {
                global: "Network".into()
            }
        );
        assert_eq!(
            command(&["msg", "why", "Network", "--json"]),
            MsgCommand::Why {
                global: "Network".into(),
                json: true
            }
        );
        let list = |json, names| MsgCommand::List { json, names };
        assert_eq!(command(&["msg", "list"]), list(false, false));
        assert_eq!(command(&["msg", "list", "--json"]), list(true, false));
        assert_eq!(command(&["msg", "list", "--names"]), list(false, true));
    }

    #[test]
    fn elements_takes_selectors_and_json() {
        assert_eq!(
            command(&["msg", "elements", "calculator"]),
            MsgCommand::Elements {
                namespace: "calculator".into(),
                id: None,
                label: None,
                role: None,
                output: None,
                json: false,
            }
        );
        let all = [
            "msg", "elements", "bar", "--id", "ok", "--label", "OK", "--role", "button",
        ];
        let all = [&all[..], &["--output", "eDP-1", "--json"]].concat();
        assert_eq!(
            request(&all),
            Request::Elements {
                namespace: "bar".into(),
                selector: ipc::Selector {
                    id: Some("ok".into()),
                    label: Some("OK".into()),
                    role: Some("button".into()),
                },
                output: Some("eDP-1".into()),
            }
        );
        assert_eq!(parse(&["msg", "elements"]).unwrap_err().exit_code(), 2);
    }

    #[test]
    fn the_elements_table_aligns_role_label_value_and_geometry() {
        let element = |role: &str, label: &str, value: &str, output: Option<&str>| ipc::Element {
            role: role.into(),
            label: label.into(),
            id: if role == "text-input" { "field" } else { "" }.into(),
            value: value.into(),
            output: output.map(String::from),
            x: 4.0,
            y: 8.5,
            width: 100.0,
            height: 20.0,
            ..ipc::Element::default()
        };
        let text = elements_table(&[
            element("button", "OK", "", None),
            element("text-input", "answer", "42", Some("eDP-1")),
        ]);
        assert_eq!(
            text,
            "button      OK                        4,8 100x20\ntext-input  answer #field @eDP-1  42  4,8 100x20"
        );
    }

    #[test]
    fn tree_takes_a_window_an_output_and_json() {
        assert_eq!(
            request(&["msg", "tree"]),
            Request::Tree {
                namespace: None,
                output: None
            }
        );
        assert_eq!(
            request(&["msg", "tree", "bar", "--output", "eDP-1", "--json"]),
            Request::Tree {
                namespace: Some("bar".into()),
                output: Some("eDP-1".into())
            }
        );
    }

    #[test]
    fn the_tree_text_indents_children_and_shows_geometry() {
        let node =
            |type_name: &str, id: &str, layout: Option<&str>, x: f64, children| ipc::TreeNode {
                type_name: type_name.into(),
                id: id.into(),
                layout: layout.map(String::from),
                x,
                y: 4.5,
                width: 120.0,
                height: 32.0,
                opacity: 1.0,
                visible: true,
                children,
                ..ipc::TreeNode::default()
            };
        let button = ipc::TreeNode {
            role: "button".into(),
            label: "OK".into(),
            opacity: 0.5,
            visible: false,
            ..node("Rectangle", "", None, 12.0, Vec::new())
        };
        let tree = ipc::Tree {
            windows: vec![
                ipc::TreeWindow {
                    namespace: "bar".into(),
                    output: Some("eDP-1".into()),
                    shown: true,
                    root: Some(node(
                        "Bar",
                        "",
                        None,
                        0.0,
                        vec![node(
                            "HorizontalLayout",
                            "row",
                            Some("horizontal"),
                            12.0,
                            vec![
                                button,
                                node("Group", "", Some("vertical"), 40.0, Vec::new()),
                            ],
                        )],
                    )),
                },
                ipc::TreeWindow {
                    namespace: "menu".into(),
                    ..ipc::TreeWindow::default()
                },
            ],
        };
        assert_eq!(
            tree_text(&tree),
            "bar @eDP-1\n  Bar  0,4.5 120\u{d7}32\n    HorizontalLayout #row  12,4.5 120\u{d7}32\n      \
             Rectangle button \"OK\"  12,4.5 120\u{d7}32 hidden opacity 0.5\n      \
             Group [vertical]  40,4.5 120\u{d7}32\nmenu (hidden)"
        );
    }

    #[test]
    fn status_takes_json() {
        assert_eq!(request(&["msg", "status"]), Request::Status);
        assert_eq!(
            command(&["msg", "status", "--json"]),
            MsgCommand::Status { json: true }
        );
        assert_eq!(
            parse(&["msg", "status", "extra"]).unwrap_err().exit_code(),
            2
        );
    }

    #[test]
    fn stats_takes_json_watch_and_sample() {
        let stats = |json, watch| MsgCommand::Stats {
            json,
            watch,
            sample: None,
        };
        assert_eq!(request(&["msg", "stats"]), Request::Stats);
        assert_eq!(command(&["msg", "stats"]), stats(false, false));
        assert_eq!(command(&["msg", "stats", "--json"]), stats(true, false));
        assert_eq!(command(&["msg", "stats", "--watch"]), stats(false, true));
        assert_eq!(
            command(&["msg", "stats", "--watch", "--json"]),
            stats(true, true)
        );
        assert_eq!(
            command(&["msg", "stats", "--sample", "60"]),
            MsgCommand::Stats {
                json: false,
                watch: false,
                sample: Some(Duration::from_secs(60)),
            }
        );
        assert_eq!(request(&["msg", "stats", "--sample", "5"]), Request::Stats);
        for wrong in [
            ["msg", "stats", "--sample", "0"],
            ["msg", "stats", "--sample", "soon"],
        ] {
            assert_eq!(parse(&wrong).unwrap_err().exit_code(), 2);
        }
        assert_eq!(
            parse(&["msg", "stats", "--sample", "5", "--watch"])
                .unwrap_err()
                .exit_code(),
            2
        );
        assert_eq!(
            parse(&["msg", "stats", "extra"]).unwrap_err().exit_code(),
            2
        );
    }

    #[test]
    fn call_passes_its_arguments_verbatim() {
        assert_eq!(
            request(&["msg", "call", "volume", "-5", "--help", "a b"]),
            Request::Call {
                name: "volume".into(),
                args: vec!["-5".into(), "--help".into(), "a b".into()],
                wait: true,
            }
        );
    }

    #[test]
    fn action_names_a_global_an_action_and_passes_its_arguments_verbatim() {
        assert_eq!(
            request(&["msg", "action", "Network", "reconnect", "-5", "a b"]),
            Request::Action {
                global: "Network".into(),
                action: "reconnect".into(),
                args: vec!["-5".into(), "a b".into()],
            }
        );
    }

    #[test]
    fn call_takes_a_timeout_for_a_deferred_answer() {
        let timeout = |args: &[&str]| match command(args) {
            MsgCommand::Call { timeout, .. } => timeout,
            other => panic!("not a call: {other:?}"),
        };
        assert_eq!(timeout(&["msg", "call", "x"]), None);
        assert_eq!(
            timeout(&["msg", "call", "--timeout", "2.5", "x", "a", "--timeout"]),
            Some(Duration::from_millis(2500))
        );
        for bad in ["0", "-1", "soon", "inf"] {
            assert_eq!(
                parse(&["msg", "call", "--timeout", bad, "x"])
                    .unwrap_err()
                    .exit_code(),
                2,
                "{bad}"
            );
        }
    }

    #[test]
    fn running_the_shell_takes_a_config() {
        let args = parse(&[]).unwrap();
        assert!(args.config.is_none() && args.action.is_none());
        let args = parse(&["--config", "tests/e2e-shell"]).unwrap();
        assert_eq!(
            args.config.unwrap(),
            std::path::Path::new("tests/e2e-shell")
        );
    }

    #[test]
    fn wrong_command_lines_are_refused_with_code_2() {
        for args in [
            &["msg"][..],
            &["msg", "relaod"],
            &["msg", "show"],
            &["msg", "show", "a", "b", "c"],
            &["msg", "call"],
            &["msg", "list", "--json", "--names"],
            &["msg", "list", "extra"],
            &["--config"],
            &["--config", "dir", "msg", "reload"],
            &["unknown"],
            &["msg", "why"],
        ] {
            let error = parse(args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn missing_arguments_are_what_gets_the_live_list() {
        use clap::error::ErrorKind;
        for args in [&["msg"][..], &["msg", "call"], &["msg", "show"]] {
            let kind = parse(args).unwrap_err().kind();
            assert!(crate::lists_what_is_missing(kind), "{args:?}: {kind:?}");
        }
        for args in [&["msg", "relaod"][..], &["msg", "show", "a", "b", "c"]] {
            let kind = parse(args).unwrap_err().kind();
            assert!(!crate::lists_what_is_missing(kind), "{args:?}: {kind:?}");
        }
        assert_eq!(
            parse(&["msg", "--help"]).unwrap_err().kind(),
            ErrorKind::DisplayHelp
        );
    }

    #[test]
    fn the_help_documents_the_exit_codes() {
        let help = Args::command()
            .find_subcommand_mut("msg")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(help.contains(EXIT_CODES), "{help}");
    }

    #[test]
    fn the_listing_reads_as_a_table() {
        assert_eq!(
            render(&listing()),
            "\
Handlers (atria msg call NAME [ARG...])
  volume-set <level: float>             Trigger
  greet <string>             -> string  Trigger
  toggle-panel                          Trigger
  greet                                 Trigger

Windows (atria msg show|hide|toggle NAMESPACE)
  panel  single      shown                \"Settings\"
  osd    per-output  hidden  eDP-1, DP-2"
        );
        assert_eq!(
            render(&Listing::default()),
            "\
Handlers (atria msg call NAME [ARG...])
  none

Windows (atria msg show|hide|toggle NAMESPACE)
  none"
        );
    }

    #[test]
    fn the_listing_is_byte_for_byte_the_aligned_table_it_was() {
        let listing = listing();
        let handlers: Vec<[String; 3]> = listing
            .handlers
            .iter()
            .map(|handler| {
                [
                    handler.usage(),
                    handler
                        .returns
                        .as_ref()
                        .map_or_else(String::new, |ty| format!("-> {ty}")),
                    handler.window.clone(),
                ]
            })
            .collect();
        let windows: Vec<[String; 5]> = listing
            .windows
            .iter()
            .map(|window| {
                [
                    window.namespace.clone(),
                    match window.instances {
                        Instances::Single => "single".into(),
                        Instances::PerOutput => "per-output".into(),
                    },
                    if window.shown { "shown" } else { "hidden" }.into(),
                    window.outputs.join(", "),
                    window
                        .title
                        .as_ref()
                        .map_or_else(String::new, |title| format!("{title:?}")),
                ]
            })
            .collect();
        let mut expected = format!(
            "Handlers (atria msg call NAME [ARG...])\n{}\nWindows (atria msg show|hide|toggle NAMESPACE)\n{}",
            crate::stats_text::tests::aligned(&handlers),
            crate::stats_text::tests::aligned(&windows)
        );
        expected.truncate(expected.trim_end().len());
        assert_eq!(render(&listing), expected);
    }

    #[test]
    fn names_are_sorted_and_unique() {
        assert_eq!(names(&listing()), "greet\ntoggle-panel\nvolume-set");
        assert_eq!(names(&Listing::default()), "");
    }

    #[test]
    fn json_is_the_wire_listing() {
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&listing()).unwrap()).unwrap();
        assert_eq!(value["handlers"][0]["name"], "volume-set");
        assert_eq!(value["handlers"][0]["parameters"][0]["type"], "float");
        assert_eq!(value["windows"][1]["instances"], "per-output");
    }

    #[test]
    fn a_refusal_prints_its_hints() {
        let report = refused(
            ErrorCode::UnknownHandler,
            "the config has no IPC handler `volum-set`".into(),
            vec!["did you mean `volume-set`?".into()],
        );
        assert_eq!(
            report,
            Failure {
                lines: vec![
                    "error: the config has no IPC handler `volum-set`".into(),
                    "  hint: did you mean `volume-set`?".into()
                ],
                code: 1
            }
        );
    }

    #[test]
    fn a_shell_with_codes_is_told_apart_by_the_code_not_the_text() {
        let older = refused(
            ErrorCode::UnknownCommand,
            "unknown command `list`".into(),
            vec![],
        );
        assert_eq!(older.code, 1);
        assert!(older.lines[0].contains("older than this atria"));
        // serde's wording means nothing once the shell sends a code
        let other = refused(
            ErrorCode::Malformed,
            "malformed request: unknown variant `x`".into(),
            vec![],
        );
        assert_eq!(
            other.lines,
            ["error: malformed request: unknown variant `x`"]
        );
    }

    #[test]
    fn the_version_line_has_both_numbers() {
        assert_eq!(version_line("0.1.0", Some(1)), "0.1.0 (protocol 1)");
        assert_eq!(version_line("0.1.0", None), "0.1.0");
    }

    #[test]
    fn no_shell_names_the_display_and_the_socket() {
        let error = Error::NotRunning {
            display: "wayland-1".into(),
            socket: PathBuf::from("/run/user/1000/atria/wayland-1/ipc.sock"),
        };
        let report = unreachable(&error, true);
        assert_eq!(report.code, 3);
        assert_eq!(
            report.lines,
            [
                "error: no shell is running on $WAYLAND_DISPLAY (wayland-1)",
                "  hint: nothing listens on /run/user/1000/atria/wayland-1/ipc.sock",
                "  hint: systemctl --user status atria"
            ]
        );
        assert_eq!(
            unreachable(&error, false).lines[0],
            "error: no shell is running on wayland-1 ($WAYLAND_DISPLAY is not set)"
        );
    }

    #[test]
    fn a_timeout_exits_with_3_and_says_how_long_it_waited() {
        for (after, said) in [
            (Duration::from_secs(5), "5 s"),
            (Duration::from_millis(2500), "2.5 s"),
        ] {
            let report = unreachable(&Error::TimedOut { after }, true);
            assert_eq!(report.code, 3);
            assert_eq!(
                report.lines[0],
                format!("error: the shell didn't answer within {said}")
            );
        }
    }

    #[test]
    fn other_failures_keep_their_chain() {
        let error = Error::Exchange {
            source: io::Error::new(io::ErrorKind::BrokenPipe, "pipe"),
        };
        let report = unreachable(&error, true);
        assert_eq!(report.code, 3);
        assert_eq!(report.lines[0], "error: talking to the shell: pipe");
        let malformed = Error::Malformed {
            source: serde_json::from_str::<Response>("{").unwrap_err(),
        };
        assert_eq!(unreachable(&malformed, true).code, 1);
    }
}
