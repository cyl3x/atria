//! `atria report`: the facts a bug report needs, as Markdown on stdout. Plain blocking I/O, like
//! `atria msg`, and an in-process `atria check` of the config.
//!
//! The report prints the value of no environment variable but `XDG_CURRENT_DESKTOP` and the
//! config's paths (from `XDG_CONFIG_HOME`), and writes `$HOME` as `~`.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use atria::{Renderer, ShellBuilder};
use atria_ipc::{self as ipc, Request, Response};

/// What a compositor's socket gets to answer a version query.
const COMPOSITOR_WITHIN: Duration = Duration::from_secs(1);
/// The longest reply read from a compositor's socket.
const COMPOSITOR_REPLY_MAX: usize = 64 * 1024;
const SWAY_MAGIC: &[u8; 6] = b"i3-ipc";
const SWAY_GET_VERSION: u32 = 7;
const SWAY_HEADER_LEN: usize = 14;

const NOT_RUNNING: &str = "not running";
const REVIEW: &str = "Review this before sharing: it can name your windows, services and files.";

/// What the report says, before it is written.
#[derive(Debug, Default, PartialEq, Eq)]
struct Facts {
    cli_version: String,
    slint: String,
    kernel: Option<String>,
    distribution: Option<String>,
    /// The compositor the session's backend talks to and its version, when known.
    compositor: Option<(String, Option<String>)>,
    desktop: Option<String>,
    /// What this command resolved from `--renderer` and `ATRIA_RENDERER`: a running shell's own
    /// choice isn't reachable over IPC.
    renderer: &'static str,
    wayland_display_set: bool,
    /// The lines of `atria check` and the lints; the reason when nothing could be checked.
    config: Vec<String>,
    shell: Option<Running>,
}

/// What a running shell answered.
#[derive(Debug, PartialEq, Eq)]
struct Running {
    version: String,
    status: String,
    stats: String,
    /// The recent warnings and errors; `Err` with the reason when the shell has no such request.
    log: Result<Vec<String>, String>,
}

pub(crate) fn run(shell: ShellBuilder, config: Option<PathBuf>, renderer: Renderer) -> ExitCode {
    let facts = gather(shell, config, renderer);
    let home = std::env::var("HOME").unwrap_or_default();
    crate::msg::print(
        std::io::stdout(),
        redact(render(&facts).trim_end(), &home),
        ExitCode::SUCCESS,
    )
}

fn gather(shell: ShellBuilder, config: Option<PathBuf>, renderer: Renderer) -> Facts {
    let renderer = match renderer {
        Renderer::Software => "software",
        Renderer::Gpu => "gpu",
    };
    let config = match crate::check_cli::check(shell, config, false) {
        Ok((checked, lints)) => checked
            .lines
            .into_iter()
            .chain(lints.iter().map(ToString::to_string))
            .collect(),
        Err(reason) => vec![reason],
    };
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    Facts {
        cli_version: env!("CARGO_PKG_VERSION").to_owned(),
        slint: i_slint_compiler::project_file::SlintEdition::current().to_string(),
        kernel: std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|release| release.trim().to_owned()),
        distribution: ["/etc/os-release", "/usr/lib/os-release"]
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| pretty_name(&text)),
        compositor: compositor(),
        desktop: var("XDG_CURRENT_DESKTOP"),
        renderer,
        wayland_display_set: std::env::var_os("WAYLAND_DISPLAY").is_some(),
        config,
        shell: running(),
    }
}

/// `PRETTY_NAME` of an os-release file.
fn pretty_name(os_release: &str) -> Option<String> {
    os_release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|name| name.trim().trim_matches(['"', '\'']).to_owned())
}

/// The shell on `$WAYLAND_DISPLAY`, when one answers.
fn running() -> Option<Running> {
    let Ok(Response::Ok {
        value: Some(version),
        protocol,
        ..
    }) = ipc::send(&Request::Version)
    else {
        return None;
    };
    let per_service = match ipc::send(&Request::Status) {
        Ok(Response::Ok { services, .. }) => crate::stats_text::render_status(&services),
        other => unanswered(&other),
    };
    let overall = match ipc::send(&Request::Stats) {
        Ok(Response::Ok {
            stats: Some(numbers),
            ..
        }) => crate::stats_text::render(&numbers, false),
        other => unanswered(&other),
    };
    let log = match ipc::send(&Request::Log) {
        Ok(Response::Ok { value, .. }) => {
            Ok(value.map_or_else(Vec::new, |lines| lines.lines().map(str::to_owned).collect()))
        }
        other => Err(unanswered(&other)),
    };
    Some(Running {
        version: crate::msg::version_line(&version, protocol),
        status: per_service,
        stats: overall,
        log,
    })
}

/// Why a request of a running shell has no answer.
fn unanswered(sent: &Result<Response, ipc::Error>) -> String {
    match sent {
        Ok(Response::Error { message, .. }) => format!("the shell refused: {message}"),
        Ok(_) => "the shell answered without it".to_owned(),
        Err(error) => atria_core::error_chain(error),
    }
}

/// The session's compositor as the runtime picks its backend, and the version it reports.
fn compositor() -> Option<(String, Option<String>)> {
    if let Some(sockets) = atria_hyprland::Sockets::from_environment() {
        let version = ask(&sockets.requests, b"j/version")
            .and_then(|reply| hyprland_version(&String::from_utf8_lossy(&reply)));
        return Some(("Hyprland".to_owned(), version));
    }
    if let Some(socket) = atria_niri::socket_from_environment() {
        let version = ask_line(&socket, b"\"Version\"\n").and_then(|reply| niri_version(&reply));
        return Some(("niri".to_owned(), version));
    }
    let socket = std::env::var_os("SWAYSOCK").filter(|socket| !socket.is_empty())?;
    let version = sway_version_reply(Path::new(&socket)).and_then(|reply| sway_version(&reply));
    Some(("sway".to_owned(), version))
}

/// Writes `request` to the socket and reads the reply to its end, or `None` when the compositor
/// doesn't answer within [`COMPOSITOR_WITHIN`].
fn ask(socket: &Path, request: &[u8]) -> Option<Vec<u8>> {
    let mut stream = connect(socket)?;
    stream.write_all(request).ok()?;
    let mut reply = Vec::new();
    stream
        .take(COMPOSITOR_REPLY_MAX as u64)
        .read_to_end(&mut reply)
        .ok()?;
    Some(reply)
}

/// Writes `request` and reads one line of reply: niri keeps the connection open for the next
/// request, so its reply has no end to read to.
fn ask_line(socket: &Path, request: &[u8]) -> Option<Vec<u8>> {
    let mut stream = connect(socket)?;
    stream.write_all(request).ok()?;
    let mut reply = Vec::new();
    BufReader::new(stream.take(COMPOSITOR_REPLY_MAX as u64))
        .read_until(b'\n', &mut reply)
        .ok()?;
    Some(reply)
}

fn connect(socket: &Path) -> Option<UnixStream> {
    let stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(COMPOSITOR_WITHIN)).ok()?;
    stream.set_write_timeout(Some(COMPOSITOR_WITHIN)).ok()?;
    Some(stream)
}

/// The payload of sway's answer to `GET_VERSION`.
fn sway_version_reply(socket: &Path) -> Option<Vec<u8>> {
    let mut stream = connect(socket)?;
    let mut request = SWAY_MAGIC.to_vec();
    request.extend(0_u32.to_ne_bytes());
    request.extend(SWAY_GET_VERSION.to_ne_bytes());
    stream.write_all(&request).ok()?;
    let mut header = [0_u8; SWAY_HEADER_LEN];
    stream.read_exact(&mut header).ok()?;
    let length = u32::from_ne_bytes(header.get(6..10)?.try_into().ok()?);
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length <= COMPOSITOR_REPLY_MAX)?;
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).ok()?;
    Some(payload)
}

/// `human_readable` of sway's reply.
fn sway_version(payload: &[u8]) -> Option<String> {
    let reply: serde_json::Value = serde_json::from_slice(payload).ok()?;
    reply.get("human_readable")?.as_str().map(str::to_owned)
}

/// The version in niri's `{"Ok":{"Version":…}}`.
fn niri_version(reply: &[u8]) -> Option<String> {
    let reply: serde_json::Value = serde_json::from_slice(reply).ok()?;
    reply.get("Ok")?.get("Version")?.as_str().map(str::to_owned)
}

/// `version` of Hyprland's `j/version` reply.
fn hyprland_version(reply: &str) -> Option<String> {
    let reply: serde_json::Value = serde_json::from_str(reply).ok()?;
    reply.get("version")?.as_str().map(str::to_owned)
}

fn render(facts: &Facts) -> String {
    let unknown = || "unknown".to_owned();
    let mut text = String::new();
    // writing to a String cannot fail
    let _infallible = write!(
        text,
        "## Versions\n\n- atria: {}\n- running shell: {}\n- Slint: {}\n- kernel: {}\n- distribution: {}\n\n",
        facts.cli_version,
        facts
            .shell
            .as_ref()
            .map_or(NOT_RUNNING, |shell| &shell.version),
        facts.slint,
        facts.kernel.clone().unwrap_or_else(unknown),
        facts.distribution.clone().unwrap_or_else(unknown),
    );
    let compositor = match &facts.compositor {
        Some((name, Some(version))) => format!("{name} {version}"),
        Some((name, None)) => format!("{name}, version unknown"),
        None => "none (neither Hyprland, niri nor sway)".to_owned(),
    };
    let _infallible = write!(
        text,
        "## Session\n\n- compositor: {compositor}\n- XDG_CURRENT_DESKTOP: {}\n- renderer (this command's, not a running shell's): {}\n- WAYLAND_DISPLAY: {}\n\n",
        facts.desktop.as_deref().unwrap_or("unset"),
        facts.renderer,
        if facts.wayland_display_set {
            "set"
        } else {
            "not set"
        },
    );
    text.push_str("## Config\n\n");
    if facts.config.is_empty() {
        text.push_str("`atria check`: no problems\n\n");
    } else {
        text.push_str(&fenced(&facts.config.join("\n")));
    }
    text.push_str("## Running shell\n\n");
    match &facts.shell {
        None => {
            text.push_str(NOT_RUNNING);
            text.push_str("\n\n");
        }
        Some(shell) => {
            let _infallible = write!(
                text,
                "`atria msg status`\n\n{}`atria msg stats`\n\n{}",
                fenced(&shell.status),
                fenced(&shell.stats)
            );
        }
    }
    text.push_str("## Recent warnings and errors\n\n");
    match facts.shell.as_ref().map(|shell| &shell.log) {
        None => text.push_str("not running\n\n"),
        Some(Err(reason)) => {
            let _infallible = write!(text, "unavailable: {reason}\n\n");
        }
        Some(Ok(lines)) if lines.is_empty() => text.push_str("none\n\n"),
        Some(Ok(lines)) => text.push_str(&fenced(&lines.join("\n"))),
    }
    text.push_str(REVIEW);
    text
}

/// `text` as a code block, followed by a blank line.
fn fenced(text: &str) -> String {
    format!("```text\n{}\n```\n\n", text.trim_end())
}

/// `text` with every `home` that is a whole path component written as `~`: `/home/me/.config`
/// but not `/home/me2`.
fn redact(text: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return text.to_owned();
    }
    let mut redacted = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(home) {
        redacted.push_str(before);
        let longer_name = after.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-');
        redacted.push_str(if longer_name { home } else { "~" });
        rest = after;
    }
    redacted.push_str(rest);
    redacted
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    fn facts() -> Facts {
        Facts {
            cli_version: "0.1.0".into(),
            slint: "1.19".into(),
            kernel: Some("6.12.1".into()),
            distribution: Some("NixOS 26.05".into()),
            compositor: Some(("sway".into(), Some("1.10.1".into()))),
            desktop: Some("sway".into()),
            renderer: "software",
            wayland_display_set: true,
            config: Vec::new(),
            shell: None,
        }
    }

    fn answering(log: Result<Vec<String>, String>) -> Running {
        Running {
            version: "0.1.0 (protocol 1)".into(),
            status: String::new(),
            stats: String::new(),
            log,
        }
    }

    fn headings(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|line| line.starts_with("## "))
            .collect()
    }

    const SECTIONS: [&str; 5] = [
        "## Versions",
        "## Session",
        "## Config",
        "## Running shell",
        "## Recent warnings and errors",
    ];

    #[test]
    fn a_report_without_a_shell_says_so_and_keeps_the_other_sections() {
        let text = render(&facts());
        assert_eq!(headings(&text), SECTIONS);
        assert!(text.contains("- running shell: not running\n"), "{text}");
        assert!(text.contains("## Running shell\n\nnot running\n"), "{text}");
        assert!(text.contains("- compositor: sway 1.10.1\n"), "{text}");
        assert!(
            text.contains("- renderer (this command's, not a running shell's): software\n"),
            "{text}"
        );
        assert!(text.contains("- WAYLAND_DISPLAY: set\n"), "{text}");
        assert!(text.contains("`atria check`: no problems"), "{text}");
        assert!(text.ends_with(REVIEW), "{text}");
    }

    #[test]
    fn a_report_with_a_shell_carries_its_answers_in_order() {
        let mut facts = facts();
        facts.config = vec![
            "error: shell.slint:3:4: Unknown property".into(),
            "warning[x]: a lint".into(),
        ];
        facts.shell = Some(Running {
            status: "Clock  running".into(),
            stats: "Process".into(),
            ..answering(Ok(vec!["+3s WARN atria: no sink".into()]))
        });
        let text = render(&facts);
        assert_eq!(headings(&text), SECTIONS);
        let at = |needle: &str| text.find(needle).unwrap_or(usize::MAX);
        assert!(
            text.contains("- running shell: 0.1.0 (protocol 1)\n"),
            "{text}"
        );
        assert!(at("shell.slint:3:4") < at("a lint"));
        assert!(at("Clock  running") < at("Process"));
        assert!(at("Process") < at("+3s WARN atria: no sink"));
        assert!(at("+3s WARN atria: no sink") < at(REVIEW));
        assert!(!text.contains("not running"), "{text}");
    }

    #[test]
    fn an_empty_or_unavailable_log_is_said() {
        let mut facts = facts();
        facts.shell = Some(answering(Ok(Vec::new())));
        assert!(render(&facts).contains("## Recent warnings and errors\n\nnone\n"));
        facts.shell = Some(answering(Err("the shell refused: unknown command".into())));
        assert!(render(&facts).contains("unavailable: the shell refused: unknown command"));
    }

    #[test]
    fn an_unknown_compositor_and_version_are_said() {
        let mut facts = facts();
        facts.compositor = Some(("Hyprland".into(), None));
        facts.kernel = None;
        let text = render(&facts);
        assert!(
            text.contains("- compositor: Hyprland, version unknown\n"),
            "{text}"
        );
        assert!(text.contains("- kernel: unknown\n"), "{text}");
        facts.compositor = None;
        assert!(render(&facts).contains("- compositor: none"));
    }

    #[test]
    fn home_is_written_as_a_tilde_where_it_is_a_whole_path() {
        let home = "/home/me";
        assert_eq!(
            redact("/home/me/.config/atria/shell.slint:3:4", home),
            "~/.config/atria/shell.slint:3:4"
        );
        assert_eq!(redact("in /home/me, and /home/me", home), "in ~, and ~");
        assert_eq!(
            redact("a=/home/me/x b=/home/me/y", "/home/me/"),
            "a=~/x b=~/y"
        );
        // another user's directory is not ours
        assert_eq!(
            redact("/home/me2/x /home/me-old", home),
            "/home/me2/x /home/me-old"
        );
        assert_eq!(redact("/home/me2 /home/me/x", home), "/home/me2 ~/x");
        assert_eq!(redact("/home", home), "/home");
    }

    #[test]
    fn an_empty_or_root_home_redacts_nothing() {
        assert_eq!(redact("/etc/x", ""), "/etc/x");
        assert_eq!(redact("/etc/x", "/"), "/etc/x");
    }

    #[test]
    fn the_distribution_is_the_pretty_name() {
        let text = "NAME=NixOS\nPRETTY_NAME=\"NixOS 26.05 (Yarara)\"\nID=nixos\n";
        assert_eq!(pretty_name(text).as_deref(), Some("NixOS 26.05 (Yarara)"));
        assert_eq!(
            pretty_name("PRETTY_NAME=Arch Linux\n").as_deref(),
            Some("Arch Linux")
        );
        assert_eq!(pretty_name("NAME=x\n"), None);
    }

    #[test]
    fn compositor_versions_come_from_their_replies() {
        let sway =
            br#"{"human_readable":"1.10.1","variant":"sway","major":1,"minor":10,"patch":1}"#;
        assert_eq!(sway_version(sway).as_deref(), Some("1.10.1"));
        assert_eq!(sway_version(br#"{"major":1}"#), None);
        assert_eq!(sway_version(b"not json"), None);
        assert_eq!(
            hyprland_version(r#"{"branch":"main","version":"0.45.2"}"#).as_deref(),
            Some("0.45.2")
        );
        assert_eq!(hyprland_version(""), None);
        assert_eq!(
            niri_version(br#"{"Ok":{"Version":"26.04 (Nixpkgs)"}}"#).as_deref(),
            Some("26.04 (Nixpkgs)")
        );
        assert_eq!(niri_version(br#"{"Err":"no"}"#), None);
    }

    /// niri answers a line and keeps the connection open for the next request.
    #[test]
    fn niri_is_asked_for_its_version_on_a_connection_it_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("niri.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            (&stream)
                .write_all(b"{\"Ok\":{\"Version\":\"26.04\"}}\n")
                .unwrap();
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).unwrap();
            request
        });
        let started = std::time::Instant::now();
        let reply = ask_line(&path, b"\"Version\"\n").unwrap();
        assert!(started.elapsed() < COMPOSITOR_WITHIN);
        assert_eq!(niri_version(&reply).as_deref(), Some("26.04"));
        assert_eq!(server.join().unwrap(), "\"Version\"\n");
    }

    /// A socket that answers like sway: the request's header, then a framed reply.
    #[test]
    fn sway_is_asked_for_its_version_in_its_framing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sway.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; SWAY_HEADER_LEN];
            stream.read_exact(&mut request).unwrap();
            let payload = br#"{"human_readable":"1.11"}"#;
            let mut reply = SWAY_MAGIC.to_vec();
            reply.extend(u32::try_from(payload.len()).unwrap().to_ne_bytes());
            reply.extend(SWAY_GET_VERSION.to_ne_bytes());
            reply.extend(payload);
            stream.write_all(&reply).unwrap();
            request
        });
        let reply = sway_version_reply(&path).unwrap();
        assert_eq!(sway_version(&reply).as_deref(), Some("1.11"));
        let request = server.join().unwrap();
        assert_eq!(request.get(..6), Some(&SWAY_MAGIC[..]));
        assert_eq!(
            request.get(10..14),
            Some(&SWAY_GET_VERSION.to_ne_bytes()[..])
        );
    }

    #[test]
    fn a_missing_socket_has_no_version() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(sway_version_reply(&dir.path().join("none")), None);
        assert_eq!(ask(&dir.path().join("none"), b"j/version"), None);
    }
}
