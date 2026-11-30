//! The parts of niri's JSON this crate reads, shaped as niri 25.08 to 26.04 send them. Missing
//! fields take their defaults and unknown ones are ignored; niri adds both between releases and
//! asks clients to ignore what they don't know. Nothing here is public.

use std::collections::HashMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Error;

/// A reply: `{"Ok": …}` or `{"Err": "…"}`.
#[derive(Debug, Deserialize)]
enum Reply<T> {
    Ok(T),
    Err(String),
}

/// Reads the reply to `request`, which wraps the response `T` in its name.
pub(crate) fn parse<T: DeserializeOwned>(request: &'static str, reply: &[u8]) -> Result<T, Error> {
    match serde_json::from_slice(reply) {
        Ok(Reply::Ok(response)) => Ok(response),
        Ok(Reply::Err(message)) => Err(Error::Refused { request, message }),
        Err(source) => Err(Error::Parse { request, source }),
    }
}

/// The response to `"Version"`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct VersionResponse {
    #[serde(rename = "Version")]
    pub(crate) version: String,
}

/// The response to `"Outputs"`, by connector name.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct OutputsResponse {
    #[serde(rename = "Outputs")]
    pub(crate) outputs: HashMap<String, OutputReply>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct OutputReply {
    /// `None` for a disabled output.
    pub(crate) logical: Option<LogicalReply>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct LogicalReply {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// A niri release: the two numbers the crate tells behaviour apart by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Version {
    pub(crate) year: u32,
    pub(crate) month: u32,
}

impl Version {
    pub(crate) const fn new(year: u32, month: u32) -> Self {
        Self { year, month }
    }

    /// Reads `25.08`, `25.11.1` and anything that starts like them (`26.04 (Nixpkgs)`,
    /// `25.08.0-dev`); `None` otherwise.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        });
        Some(Self::new(numbers.next()??, numbers.next()??))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct WorkspaceReply {
    pub(crate) id: u64,
    pub(crate) idx: u8,
    pub(crate) name: Option<String>,
    pub(crate) output: Option<String>,
    pub(crate) is_urgent: bool,
    /// Shown on its output.
    pub(crate) is_active: bool,
    pub(crate) is_focused: bool,
    pub(crate) active_window_id: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct WindowReply {
    pub(crate) id: u64,
    pub(crate) title: Option<String>,
    pub(crate) app_id: Option<String>,
    /// 0 for a client in another PID namespace.
    pub(crate) pid: Option<i64>,
    pub(crate) workspace_id: Option<u64>,
    pub(crate) is_focused: bool,
    pub(crate) is_floating: bool,
    pub(crate) is_urgent: bool,
    pub(crate) layout: LayoutReply,
    pub(crate) focus_timestamp: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct Timestamp {
    secs: u64,
    nanos: u32,
}

impl Timestamp {
    /// What orders two timestamps.
    pub(crate) fn key(self) -> (u64, u32) {
        (self.secs, self.nanos)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub(crate) struct LayoutReply {
    /// The column and the row, from 1, of a tiled window.
    pub(crate) pos_in_scrolling_layout: Option<(u64, u64)>,
    pub(crate) tile_size: (f64, f64),
    /// In the workspace view, relative to its output: given for floating windows, and for tiled
    /// ones by niri releases after 26.04.
    pub(crate) tile_pos_in_workspace_view: Option<(f64, f64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct KeyboardLayoutsReply {
    pub(crate) names: Vec<String>,
    pub(crate) current_idx: u8,
}

/// What a line of the event stream says, as far as this crate reads it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    WorkspacesChanged(Vec<WorkspaceReply>),
    WorkspaceUrgencyChanged {
        id: u64,
        urgent: bool,
    },
    WorkspaceActivated {
        id: u64,
        focused: bool,
    },
    WorkspaceActiveWindowChanged {
        id: u64,
        window: Option<u64>,
    },
    WindowsChanged(Vec<WindowReply>),
    WindowOpenedOrChanged(Box<WindowReply>),
    WindowClosed(u64),
    WindowFocusChanged(Option<u64>),
    WindowUrgencyChanged {
        id: u64,
        urgent: bool,
    },
    WindowLayoutsChanged(Vec<(u64, LayoutReply)>),
    KeyboardLayoutsChanged(KeyboardLayoutsReply),
    KeyboardLayoutSwitched(u8),
    OverviewOpenedOrClosed(bool),
    ConfigLoaded,
    /// The reply to the request, a variant this crate doesn't read, or one it can't read.
    Ignored,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Workspaces {
    workspaces: Vec<WorkspaceReply>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Windows {
    windows: Vec<WindowReply>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Opened {
    window: WindowReply,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Urgency {
    id: u64,
    urgent: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Activated {
    id: u64,
    focused: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ActiveWindow {
    workspace_id: u64,
    active_window_id: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Id {
    id: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Layouts {
    changes: Vec<(u64, LayoutReply)>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Keyboards {
    keyboard_layouts: KeyboardLayoutsReply,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Switched {
    idx: u8,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Overview {
    is_open: bool,
}

/// Reads one line of the event stream. The variant is read by its name first, so one this crate
/// doesn't know is skipped, where it would end a stream read as a whole. A known variant with a
/// payload this crate can't read is an error: skipping it would leave the state stale, so the run
/// starts again from niri's whole state.
pub(crate) fn parse_event(line: &str) -> Result<Event, Error> {
    let Ok(Value::Object(variants)) = serde_json::from_str(line) else {
        return Ok(Event::Ignored);
    };
    let Some((name, payload)) = variants.into_iter().next() else {
        return Ok(Event::Ignored);
    };
    match name.as_str() {
        "WorkspacesChanged" => read(payload, |it: Workspaces| {
            Event::WorkspacesChanged(it.workspaces)
        }),
        "WorkspaceUrgencyChanged" => read(payload, |it: Urgency| {
            Event::WorkspaceUrgencyChanged {
                id: it.id,
                urgent: it.urgent,
            }
        }),
        "WorkspaceActivated" => read(payload, |it: Activated| Event::WorkspaceActivated {
            id: it.id,
            focused: it.focused,
        }),
        "WorkspaceActiveWindowChanged" => read(payload, |it: ActiveWindow| {
            Event::WorkspaceActiveWindowChanged {
                id: it.workspace_id,
                window: it.active_window_id,
            }
        }),
        "WindowsChanged" => read(payload, |it: Windows| {
            Event::WindowsChanged(it.windows)
        }),
        "WindowOpenedOrChanged" => read(payload, |it: Opened| {
            Event::WindowOpenedOrChanged(Box::new(it.window))
        }),
        "WindowClosed" => read(payload, |it: Id| {
            it.id.map_or(Event::Ignored, Event::WindowClosed)
        }),
        "WindowFocusChanged" => read(payload, |it: Id| Event::WindowFocusChanged(it.id)),
        "WindowUrgencyChanged" => read(payload, |it: Urgency| Event::WindowUrgencyChanged {
            id: it.id,
            urgent: it.urgent,
        }),
        "WindowLayoutsChanged" => read(payload, |it: Layouts| {
            Event::WindowLayoutsChanged(it.changes)
        }),
        "KeyboardLayoutsChanged" => read(payload, |it: Keyboards| {
            Event::KeyboardLayoutsChanged(it.keyboard_layouts)
        }),
        "KeyboardLayoutSwitched" => read(payload, |it: Switched| {
            Event::KeyboardLayoutSwitched(it.idx)
        }),
        "OverviewOpenedOrClosed" => read(payload, |it: Overview| {
            Event::OverviewOpenedOrClosed(it.is_open)
        }),
        "ConfigLoaded" => Ok(Event::ConfigLoaded),
        _ => Ok(Event::Ignored),
    }
}

fn read<T: DeserializeOwned>(
    payload: Value,
    event: impl FnOnce(T) -> Event,
) -> Result<Event, Error> {
    serde_json::from_value(payload)
        .map(event)
        .map_err(|source| Error::Parse {
            request: "EventStream",
            source,
        })
}

#[cfg(test)]
mod tests {
    use proptest::prop_assert_eq;

    use super::*;

    #[test]
    fn versions_read_as_niri_writes_them() {
        assert_eq!(Version::parse("25.08"), Some(Version::new(25, 8)));
        assert_eq!(Version::parse("25.11.1"), Some(Version::new(25, 11)));
        assert_eq!(Version::parse("26.04 (Nixpkgs)"), Some(Version::new(26, 4)));
        assert_eq!(Version::parse("25.08.0-dev"), Some(Version::new(25, 8)));
        assert_eq!(Version::parse("unknown"), None);
        assert_eq!(Version::parse(""), None);
        assert_eq!(Version::parse("25"), None);
        assert!(Version::new(25, 11) > Version::new(25, 8));
        assert!(Version::new(26, 1) > Version::new(25, 12));
    }

    #[test]
    fn a_reply_is_ok_or_an_error_and_anything_else_is_a_parse_error() {
        let ok: VersionResponse = parse("Version", br#"{"Ok":{"Version":"25.08"}}"#).unwrap();
        assert_eq!(ok.version, "25.08");
        assert!(matches!(
            parse::<VersionResponse>("Version", br#"{"Err":"nope"}"#),
            Err(Error::Refused {
                request: "Version",
                ..
            })
        ));
        for garbage in [
            &b""[..],
            b"[]",
            b"{\"Ok\":1}",
            b"not json",
            b"{\"Maybe\":1}",
        ] {
            assert!(
                matches!(
                    parse::<VersionResponse>("Version", garbage),
                    Err(Error::Parse { .. })
                ),
                "{garbage:?}"
            );
        }
    }

    #[test]
    fn unknown_variants_and_non_events_are_ignored() {
        for line in [
            r#"{"Ok":"Handled"}"#,
            r#"{"CastsChanged":{"casts":[]}}"#,
            r#"{"SomethingNew":{"a":1}}"#,
            r#""Handled""#,
            "{}",
            "[]",
            "not json",
            "",
        ] {
            assert_eq!(parse_event(line).unwrap(), Event::Ignored, "{line}");
        }
    }

    #[test]
    fn a_known_variant_with_a_payload_of_the_wrong_shape_is_an_error() {
        for line in [
            r#"{"WindowClosed":{"id":"two"}}"#,
            r#"{"WorkspacesChanged":{"workspaces":3}}"#,
        ] {
            assert!(
                matches!(
                    parse_event(line),
                    Err(Error::Parse {
                        request: "EventStream",
                        ..
                    })
                ),
                "{line}"
            );
        }
        assert_eq!(parse_event(r#"{"WindowClosed":{}}"#).unwrap(), Event::Ignored);
    }

    #[test]
    fn unknown_fields_are_ignored_and_missing_ones_default() {
        let Ok(Event::WindowOpenedOrChanged(window)) = parse_event(
            r#"{"WindowOpenedOrChanged":{"window":{"id":7,"future":[1],"layout":{"tile_size":[1.5,2.0],"later":true}}}}"#,
        ) else {
            panic!("not a window");
        };
        assert_eq!(window.id, 7);
        assert_eq!(window.title, None);
        assert_eq!(window.layout.tile_size, (1.5, 2.0));
        assert_eq!(window.layout.tile_pos_in_workspace_view, None);
    }

    proptest::proptest! {
        #[test]
        fn no_line_makes_the_parser_panic(line in ".*") {
            let _event = parse_event(&line);
            let _version = Version::parse(&line);
        }

        #[test]
        fn a_version_with_any_tail_reads_by_its_first_two_numbers(
            year in 0u32..1000, month in 0u32..100, tail in ".{0,20}"
        ) {
            proptest::prop_assume!(!tail.starts_with(|c: char| c.is_ascii_digit()));
            prop_assert_eq!(
                Version::parse(&format!("{year}.{month}{tail}")),
                Some(Version::new(year, month))
            );
        }
    }
}
