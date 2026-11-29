//! The lines of Hyprland's event socket: `NAME>>DATA`, one per event, a newline after each.
//! Events carry ids and names, never the state, so the service reads the state again on those that
//! can change it: the workspaces and monitors on the first kind, which also tells the focus, and
//! the windows on the second.

use crate::reply::Address;

/// What a line means to the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// An event that can change a workspace, a monitor or which of them has the focus.
    Workspaces,
    /// An event that can change a window, or a monitor's area (a layer surface).
    Windows,
    /// `activewindowv2`: the window that has the focus now, `None` when no window has (a layer
    /// surface has the keyboard, or the last window closed).
    Active(Option<Address>),
    /// `urgent`: a window asks for attention. Hyprland sends the event and keeps no flag.
    Urgent(Address),
    /// `closewindow`.
    Closed(Address),
    /// `windowtitlev2`: the window's title, which the held windows take without a read.
    Title(Address, String),
    /// `activelayout`: a keyboard changed its layout; the keyboards are read again.
    Layout,
    /// `configreloaded`: everything is read again, the keyboards included, since the config may
    /// have changed their layouts.
    Reloaded,
    /// `submap`: the keyboard entered the submap, or the default one for an empty name.
    Submap(String),
    /// `custom`, the text of an `event` dispatcher (`bind = …, event, atria call x`).
    Custom(String),
    /// Any other event.
    Ignored,
}

/// The events that can change the workspaces and monitors, by their names. The `v2` events
/// replace the ones before them, which Hyprland still sends beside them; only the `v2` are listed,
/// so a change is read once.
const WORKSPACES: &[&str] = &[
    "workspacev2",
    "createworkspacev2",
    "destroyworkspacev2",
    "moveworkspacev2",
    "renameworkspace",
    "changeworkspaceid",
    "focusedmonv2",
    "monitoraddedv2",
    "monitorremovedv2",
    "activespecialv2",
];

/// The events that can change a window, as [`WORKSPACES`] are listed.
const WINDOWS: &[&str] = &[
    "openwindow",
    "movewindowv2",
    "fullscreen",
    "changefloatingmode",
    "togglegroup",
    "moveintogroup",
    "moveoutofgroup",
    "pin",
    // a layer surface with an exclusive zone changes the area of the workspaces
    "openlayer",
    "closelayer",
];

/// Reads one line, without its newline.
pub(crate) fn parse(line: &str) -> Event {
    let Some((name, data)) = line.split_once(">>") else {
        return Event::Ignored;
    };
    match name {
        "activewindowv2" => Event::Active(Address::parse(data)),
        "urgent" => Address::parse(data).map_or(Event::Ignored, Event::Urgent),
        "windowtitlev2" => data
            .split_once(',')
            .and_then(|(address, title)| {
                Some(Event::Title(Address::parse(address)?, title.to_owned()))
            })
            .unwrap_or(Event::Windows),
        "closewindow" => Address::parse(data).map_or(Event::Windows, Event::Closed),
        "activelayout" => Event::Layout,
        "configreloaded" => Event::Reloaded,
        "custom" => Event::Custom(data.to_owned()),
        "submap" => Event::Submap(submap_name(data).to_owned()),
        name if WORKSPACES.contains(&name) => Event::Workspaces,
        name if WINDOWS.contains(&name) => Event::Windows,
        _ => Event::Ignored,
    }
}

/// The default submap's name in what Hyprland reports: empty in `submap` events, `default` in the
/// reply to the `submap` request; `reset` is what a config calls it. The global shows it empty.
pub(crate) fn submap_name(reported: &str) -> &str {
    match reported.trim() {
        "default" | "reset" => "",
        name => name,
    }
}

/// What a `custom` event asks of the shell: the rest of `atria <rest>`, as a line of
/// `atria msg`, or `None` for every other event.
pub(crate) fn shell_request(data: &str) -> Option<&str> {
    let rest = data.trim_start().strip_prefix("atria ")?.trim();
    (!rest.is_empty()).then_some(rest)
}

/// The longest line kept: Hyprland's events are short, so a longer one is no event.
const MAX_LINE: usize = 64 * 1024;

/// Bytes received from the event socket, cut into lines. A read may end in the middle of one.
#[derive(Debug, Default)]
pub(crate) struct Lines {
    pending: Vec<u8>,
    /// The rest of a line longer than [`MAX_LINE`] is being dropped.
    skipping: bool,
}

impl Lines {
    /// The buffer a read appends to.
    pub(crate) fn buffer(&mut self) -> &mut Vec<u8> {
        &mut self.pending
    }

    /// Takes the complete lines out of what was received, leaving a partial one for the next read.
    /// Bytes that aren't UTF-8 are replaced.
    pub(crate) fn take(&mut self) -> Vec<String> {
        if self.skipping {
            let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') else {
                self.pending.clear();
                return Vec::new();
            };
            self.pending.drain(..=end);
            self.skipping = false;
        }
        let Some(end) = self.pending.iter().rposition(|byte| *byte == b'\n') else {
            if self.pending.len() > MAX_LINE {
                self.pending.clear();
                self.skipping = true;
            }
            return Vec::new();
        };
        let rest = self.pending.split_off(end.saturating_add(1));
        let complete = std::mem::replace(&mut self.pending, rest);
        String::from_utf8_lossy(&complete)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_never_ends_is_dropped_not_kept() {
        let mut lines = Lines::default();
        for _ in 0..64 {
            lines.buffer().extend(std::iter::repeat_n(b'a', 64 * 1024));
            assert_eq!(lines.take(), Vec::<String>::new());
            assert!(lines.buffer().len() <= 2 * MAX_LINE);
        }
        lines.buffer().extend_from_slice(b"aaa\nclosewindow>>1\n");
        assert_eq!(lines.take(), ["closewindow>>1"]);
    }

    #[test]
    fn the_events_that_carry_a_window_are_read() {
        assert_eq!(
            parse("activewindowv2>>55d0c8f0"),
            Event::Active(Some(Address(0x55d0_c8f0)))
        );
        assert_eq!(parse("activewindowv2>>"), Event::Active(None));
        assert_eq!(
            parse("urgent>>55d0c8f0"),
            Event::Urgent(Address(0x55d0_c8f0))
        );
        assert_eq!(
            parse("closewindow>>55d0c8f0"),
            Event::Closed(Address(0x55d0_c8f0))
        );
    }

    #[test]
    fn a_layout_change_and_a_reload_are_told_apart_from_the_rest() {
        assert_eq!(
            parse("activelayout>>at-translated-set-2-keyboard,German"),
            Event::Layout
        );
        assert_eq!(parse("configreloaded>>"), Event::Reloaded);
    }

    #[test]
    fn a_close_that_names_no_window_still_changes_the_state() {
        assert_eq!(parse("closewindow>>"), Event::Windows);
    }

    #[test]
    fn a_retitle_carries_the_title_with_its_commas() {
        assert_eq!(
            parse("windowtitlev2>>55d0c8f0,a, b"),
            Event::Title(Address(0x55d0_c8f0), "a, b".to_owned())
        );
        assert_eq!(parse("windowtitlev2>>nothing"), Event::Windows);
    }

    #[test]
    fn the_events_that_change_the_state_are_read_again_once_each() {
        for line in [
            "openwindow>>55d0c8f0,1,kitty,~",
            "movewindowv2>>55d0c8f0,2,2",
            "fullscreen>>1",
            "openlayer>>panel",
            "closelayer>>panel",
        ] {
            assert_eq!(parse(line), Event::Windows, "{line}");
        }
        for line in [
            "workspacev2>>2,2",
            "focusedmonv2>>DP-1,2",
            "activespecialv2>>special:scratch,special:scratch,DP-1",
        ] {
            assert_eq!(parse(line), Event::Workspaces, "{line}");
        }
        // the v1 twins arrive in the same burst as their v2
        for line in ["workspace>>2", "activewindow>>kitty,~", "movewindow>>55,2"] {
            assert_eq!(parse(line), Event::Ignored, "{line}");
        }
    }

    #[test]
    fn other_events_and_lines_that_are_not_events_are_ignored() {
        for line in ["bell>>", "no separator", "", "screencast>>1,2"] {
            assert_eq!(parse(line), Event::Ignored, "{line}");
        }
    }

    #[test]
    fn a_submap_event_names_the_submap_and_the_default_one_is_empty() {
        assert_eq!(parse("submap>>resize"), Event::Submap("resize".into()));
        assert_eq!(parse("submap>>"), Event::Submap(String::new()));
        assert_eq!(parse("submap>>reset"), Event::Submap(String::new()));
        assert_eq!(submap_name("default\n"), "");
        assert_eq!(submap_name("resize\n"), "resize");
    }

    #[test]
    fn an_urgent_event_without_an_address_is_ignored() {
        assert_eq!(parse("urgent>>"), Event::Ignored);
        assert_eq!(parse("urgent>>zz"), Event::Ignored);
    }

    #[test]
    fn a_custom_event_keeps_everything_after_the_separator() {
        assert_eq!(
            parse("custom>>atria call a>>b"),
            Event::Custom("atria call a>>b".into())
        );
    }

    #[test]
    fn only_atria_events_reach_the_shell() {
        assert_eq!(shell_request("atria call x"), Some("call x"));
        assert_eq!(
            shell_request("atria call switcher-next"),
            Some("call switcher-next")
        );
        assert_eq!(shell_request(" atria  call x "), Some("call x"));
        assert_eq!(shell_request("atria"), None);
        assert_eq!(shell_request("atria "), None);
        assert_eq!(shell_request("atriax call x"), None);
        assert_eq!(shell_request("other call x"), None);
        assert_eq!(shell_request("exec atria msg call x"), None);
    }

    #[test]
    fn a_line_split_across_reads_is_taken_once_it_is_complete() {
        let mut lines = Lines::default();
        lines
            .buffer()
            .extend_from_slice(b"workspacev2>>1,1\nactivewin");
        assert_eq!(lines.take(), ["workspacev2>>1,1"]);
        assert_eq!(lines.take(), Vec::<String>::new());
        lines.buffer().extend_from_slice(b"dowv2>>ff\nurgent>>1");
        assert_eq!(lines.take(), ["activewindowv2>>ff"]);
        lines.buffer().extend_from_slice(b"0\n\n");
        assert_eq!(lines.take(), ["urgent>>10"]);
    }

    #[test]
    fn a_line_split_inside_a_character_is_not_cut_in_two() {
        let mut lines = Lines::default();
        let line = "windowtitlev2>>1,é\n".as_bytes();
        let (first, second) = line.split_at(line.len() - 2);
        lines.buffer().extend_from_slice(first);
        assert_eq!(lines.take(), Vec::<String>::new());
        lines.buffer().extend_from_slice(second);
        assert_eq!(lines.take(), ["windowtitlev2>>1,é"]);
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    /// What `take` returns for `stream` received in pieces cut at `cuts`.
    fn lines_in_pieces(stream: &[u8], cuts: &[usize]) -> Vec<String> {
        let mut lines = Lines::default();
        let mut taken = Vec::new();
        let mut rest = stream;
        for cut in cuts.iter().copied().chain(std::iter::once(usize::MAX)) {
            let (piece, after) = rest.split_at(cut.min(rest.len()));
            rest = after;
            lines.buffer().extend_from_slice(piece);
            taken.extend(lines.take());
        }
        taken
    }

    proptest! {
        #[test]
        fn a_line_of_any_text_is_read_without_panicking(line in "\\PC{0,80}") {
            drop(parse(&line));
            let _ = shell_request(&line);
        }

        #[test]
        fn a_line_of_any_name_and_data_is_read_without_panicking(name in "\\PC{0,20}", data in "\\PC{0,40}") {
            drop(parse(&format!("{name}>>{data}")));
        }

        #[test]
        fn an_address_prints_as_it_parses(value: u64) {
            prop_assert_eq!(Address::parse(&Address(value).to_string()), Some(Address(value)));
        }

        #[test]
        fn an_address_of_any_text_is_read_without_panicking(text in "\\PC{0,24}") {
            let _ = Address::parse(&text);
        }

        #[test]
        fn lines_come_out_the_same_whatever_the_reads(
            stream in vec(any::<u8>(), 0..200),
            cuts in vec(0_usize..30, 0..10),
        ) {
            prop_assert_eq!(lines_in_pieces(&stream, &cuts), lines_in_pieces(&stream, &[]));
        }

        #[test]
        fn text_lines_come_out_whole_in_order(
            sent in vec("[^\\n\\r]{0,30}", 0..8),
            cuts in vec(0_usize..20, 0..10),
        ) {
            let stream = sent.join("\n") + if sent.is_empty() { "" } else { "\n" };
            let expected: Vec<String> = sent.into_iter().filter(|line| !line.is_empty()).collect();
            prop_assert_eq!(lines_in_pieces(stream.as_bytes(), &cuts), expected);
        }
    }
}
