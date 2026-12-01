//! The `dispatch` requests the `Compositor` commands become. Hyprland 0.55 and later can be
//! configured in Lua, and 0.57 only is: `dispatch` then evaluates its argument as `hl.dispatch(…)`.
//! Before that, and with a hyprlang config, it takes a dispatcher and its argument. A `Compositor`
//! command names a window or workspace the latest state lists, and the request is built from what
//! Hyprland reported about it, not from the config's text. The exception is a workspace number no
//! workspace has yet, which Hyprland makes when it is shown or moved to: the request holds the
//! number parsed from the id, never its text. `dispatch` and the special workspaces' names are the
//! config's own text.

use atria_compositor::WorkspaceId;

use crate::reply::{Address, Version};

/// The language `dispatch` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Syntax {
    /// `dispatch hl.dsp.focus({ window = "address:0x…" })`.
    Lua,
    /// `dispatch focuswindow address:0x…`.
    Dispatchers,
}

impl Syntax {
    /// The first Hyprland whose config can be Lua; `j/status` says which a session uses.
    pub(crate) const LUA_AVAILABLE: Version = Version::new(0, 55);
    /// The first Hyprland whose config is only Lua.
    pub(crate) const LUA_ONLY: Version = Version::new(0, 57);
}

/// How a workspace is named to `dispatch`, as the state's [`WorkspaceId`] says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selector {
    /// `5`.
    Number(u32),
    /// `name:web`.
    Name(String),
}

impl Selector {
    /// The id the `Compositor` state gives the workspace: the number as text, or `name:` and the
    /// name, which is how a workspace without a number is selected and so what the global passes
    /// back.
    pub(crate) fn id(&self) -> WorkspaceId {
        match self {
            Self::Number(number) => WorkspaceId(number.to_string()),
            Self::Name(name) => WorkspaceId(format!("name:{name}")),
        }
    }

    /// The selector of an id that is a workspace number as `id` writes it, for a workspace the
    /// state doesn't list yet; `None` for a name, which only a workspace Hyprland reported can
    /// carry into a request.
    pub(crate) fn of_number(id: &WorkspaceId) -> Option<Self> {
        let WorkspaceId(text) = id;
        let number = text.parse::<u32>().ok().filter(|number| *number > 0)?;
        (number.to_string() == *text).then_some(Self::Number(number))
    }
}

/// The request that focuses the window, which switches to its workspace.
pub(crate) fn focus_window(syntax: Syntax, address: Address) -> String {
    match syntax {
        Syntax::Lua => format!("dispatch hl.dsp.focus({{ window = \"address:{address}\" }})"),
        Syntax::Dispatchers => format!("dispatch focuswindow address:{address}"),
    }
}

/// The request that asks the window to close, as its close button does.
pub(crate) fn close_window(syntax: Syntax, address: Address) -> String {
    match syntax {
        Syntax::Lua => {
            format!("dispatch hl.dsp.window.close({{ window = \"address:{address}\" }})")
        }
        Syntax::Dispatchers => format!("dispatch closewindow address:{address}"),
    }
}

/// How `dispatch` names the workspace: its number, or `name:` and its name; `None` for a name with
/// a control character, which would end the request.
fn selector_text(workspace: &Selector) -> Option<String> {
    let WorkspaceId(text) = workspace.id();
    (!text.chars().any(char::is_control)).then_some(text)
}

/// The request that shows the workspace on its monitor and focuses it; `None` for a name no
/// request holds: with a control character (it would end the request), or, to a dispatcher, with
/// spaces at either end (Hyprland trims the argument, which names another workspace).
pub(crate) fn activate_workspace(syntax: Syntax, workspace: &Selector) -> Option<String> {
    let selector = selector_text(workspace)?;
    match syntax {
        Syntax::Lua => Some(format!(
            "dispatch hl.dsp.focus({{ workspace = \"{}\" }})",
            lua_escaped(&selector)
        )),
        Syntax::Dispatchers => {
            (selector.trim() == selector).then(|| format!("dispatch workspace {selector}"))
        }
    }
}

/// The request that moves the window to the workspace and leaves the focus where it is; `None` for
/// a name no request holds: as for [`activate_workspace`], and, to a dispatcher, with a comma,
/// which separates the workspace from the window in its argument.
pub(crate) fn move_to_workspace(
    syntax: Syntax,
    address: Address,
    workspace: &Selector,
) -> Option<String> {
    let selector = selector_text(workspace)?;
    match syntax {
        Syntax::Lua => Some(format!(
            "dispatch hl.dsp.window.move({{ workspace = \"{}\", follow = false, window = \"address:{address}\" }})",
            lua_escaped(&selector)
        )),
        Syntax::Dispatchers => (selector.trim() == selector && !selector.contains(','))
            .then(|| format!("dispatch movetoworkspacesilent {selector},address:{address}")),
    }
}

/// A special workspace's name as a request can hold it; `None` for an empty one (Hyprland reads
/// that as its default special workspace, which is no name a config gave) and one with a control
/// character, which would end the request. A dispatcher can't take one with a comma (it
/// separates the window in `movetoworkspacesilent`) or spaces at either end (Hyprland trims it).
fn special_name(syntax: Syntax, name: &str) -> Option<&str> {
    let holdable = !name.is_empty() && !name.chars().any(char::is_control);
    let for_syntax = match syntax {
        Syntax::Lua => true,
        Syntax::Dispatchers => name.trim() == name && !name.contains(','),
    };
    (holdable && for_syntax).then_some(name)
}

/// The request that shows the special workspace `name` on the focused monitor, or hides it where
/// it is shown; `None` for a name no request holds.
pub(crate) fn toggle_special(syntax: Syntax, name: &str) -> Option<String> {
    let name = special_name(syntax, name)?;
    Some(match syntax {
        Syntax::Lua => format!(
            "dispatch hl.dsp.workspace.toggle_special(\"{}\")",
            lua_escaped(name)
        ),
        Syntax::Dispatchers => format!("dispatch togglespecialworkspace {name}"),
    })
}

/// The request that moves the window to the special workspace `name` and leaves the focus where
/// it is; `None` for a name no request holds.
pub(crate) fn move_to_special(syntax: Syntax, address: Address, name: &str) -> Option<String> {
    let name = special_name(syntax, name)?;
    Some(match syntax {
        Syntax::Lua => format!(
            "dispatch hl.dsp.window.move({{ workspace = \"special:{}\", follow = false, window = \"address:{address}\" }})",
            lua_escaped(name)
        ),
        Syntax::Dispatchers => {
            format!("dispatch movetoworkspacesilent special:{name},address:{address}")
        }
    })
}

/// The request that runs the config's own dispatcher as written.
pub(crate) fn dispatch(command: &str) -> String {
    format!("dispatch {command}")
}

/// The request that makes the window float, or tile again.
pub(crate) fn set_floating(syntax: Syntax, address: Address, floating: bool) -> String {
    match (syntax, floating) {
        (Syntax::Lua, _) => {
            let action = if floating { "enable" } else { "disable" };
            format!(
                "dispatch hl.dsp.window.float({{ action = \"{action}\", window = \"address:{address}\" }})"
            )
        }
        (Syntax::Dispatchers, true) => format!("dispatch setfloating address:{address}"),
        (Syntax::Dispatchers, false) => format!("dispatch settiled address:{address}"),
    }
}

/// The requests that make the window fullscreen, or end its fullscreen, in order. The dispatcher
/// of hyprlang acts on the focused window only, so it takes the focus first; Lua names the window.
pub(crate) fn set_fullscreen(syntax: Syntax, address: Address, fullscreen: bool) -> Vec<String> {
    let action = if fullscreen { "set" } else { "unset" };
    match syntax {
        Syntax::Lua => vec![format!(
            "dispatch hl.dsp.window.fullscreen({{ mode = \"fullscreen\", action = \"{action}\", window = \"address:{address}\" }})"
        )],
        Syntax::Dispatchers => vec![
            focus_window(syntax, address),
            format!("dispatch fullscreen 0 {action}"),
        ],
    }
}

/// The request that switches every keyboard to the layout at `index` of its layouts.
/// `switchxkblayout` is a command of `hyprctl`, not a dispatcher, so both languages send it alike.
pub(crate) fn switch_keyboard_layout(index: usize) -> String {
    format!("switchxkblayout all {index}")
}

/// `text` for the inside of a Lua string in double quotes: the two characters that would end or
/// bend the string are escaped, and `selector_text` has refused control characters.
fn lua_escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Address = Address(0x55d0_c8f0);

    #[test]
    fn a_window_is_closed_by_its_address_in_either_language() {
        assert_eq!(
            close_window(Syntax::Lua, WINDOW),
            r#"dispatch hl.dsp.window.close({ window = "address:0x55d0c8f0" })"#
        );
        assert_eq!(
            close_window(Syntax::Dispatchers, WINDOW),
            "dispatch closewindow address:0x55d0c8f0"
        );
    }

    #[test]
    fn a_window_is_focused_by_its_address_in_either_language() {
        assert_eq!(
            focus_window(Syntax::Lua, WINDOW),
            r#"dispatch hl.dsp.focus({ window = "address:0x55d0c8f0" })"#
        );
        assert_eq!(
            focus_window(Syntax::Dispatchers, WINDOW),
            "dispatch focuswindow address:0x55d0c8f0"
        );
    }

    #[test]
    fn a_numbered_workspace_is_activated_by_its_number() {
        let workspace = Selector::Number(7);
        assert_eq!(
            activate_workspace(Syntax::Lua, &workspace).as_deref(),
            Some(r#"dispatch hl.dsp.focus({ workspace = "7" })"#)
        );
        assert_eq!(
            activate_workspace(Syntax::Dispatchers, &workspace).as_deref(),
            Some("dispatch workspace 7")
        );
    }

    #[test]
    fn a_named_workspace_is_activated_by_name() {
        let workspace = Selector::Name("web 2".into());
        assert_eq!(
            activate_workspace(Syntax::Lua, &workspace).as_deref(),
            Some(r#"dispatch hl.dsp.focus({ workspace = "name:web 2" })"#)
        );
        assert_eq!(
            activate_workspace(Syntax::Dispatchers, &workspace).as_deref(),
            Some("dispatch workspace name:web 2")
        );
    }

    #[test]
    fn the_ids_of_workspaces_say_how_they_are_selected() {
        assert_eq!(Selector::Number(3).id(), WorkspaceId("3".into()));
        assert_eq!(
            Selector::Name("web".into()).id(),
            WorkspaceId("name:web".into())
        );
    }

    #[test]
    fn a_workspace_name_cannot_end_a_lua_string_or_start_another_call() {
        let name = r#"a"}); hl.dsp.exit({}); ("#;
        let line = activate_workspace(Syntax::Lua, &Selector::Name(name.into())).unwrap();
        // every quote of the name is escaped, so the string ends only at the closing quote
        assert_eq!(
            line,
            r#"dispatch hl.dsp.focus({ workspace = "name:a\"}); hl.dsp.exit({}); (" })"#
        );
        let mut previous = ' ';
        let unescaped_quotes = line
            .chars()
            .filter(|character| {
                let unescaped = *character == '"' && previous != '\\';
                previous = *character;
                unescaped
            })
            .count();
        assert_eq!(unescaped_quotes, 2, "{line}");
    }

    #[test]
    fn a_backslash_cannot_escape_the_closing_quote() {
        let line = activate_workspace(Syntax::Lua, &Selector::Name("end\\".into())).unwrap();
        assert_eq!(
            line,
            r#"dispatch hl.dsp.focus({ workspace = "name:end\\" })"#
        );
    }

    #[test]
    fn a_name_with_a_control_character_sends_nothing() {
        for name in ["a\nb", "a\rb", "a\0b", "a\tb", "a\u{7f}b"] {
            for syntax in [Syntax::Lua, Syntax::Dispatchers] {
                assert_eq!(
                    activate_workspace(syntax, &Selector::Name(name.into())),
                    None,
                    "{name:?}"
                );
            }
        }
    }

    #[test]
    fn a_dispatcher_refuses_a_name_with_spaces_at_its_end() {
        let name = Selector::Name("web ".into());
        assert_eq!(activate_workspace(Syntax::Dispatchers, &name), None);
        // the argument starts with `name:`, so a space at the start of the name is kept
        let name = Selector::Name(" web".into());
        assert_eq!(
            activate_workspace(Syntax::Dispatchers, &name).as_deref(),
            Some("dispatch workspace name: web")
        );
        assert!(activate_workspace(Syntax::Lua, &Selector::Name("web ".into())).is_some());
    }

    #[test]
    fn only_a_workspace_number_selects_a_workspace_no_state_lists() {
        let id = |text: &str| WorkspaceId(text.to_owned());
        assert_eq!(Selector::of_number(&id("7")), Some(Selector::Number(7)));
        for refused in [
            "0",
            "007",
            "-1",
            "+3",
            " 3",
            "3 ",
            "name:web",
            "special:x",
            "",
            "4294967296",
        ] {
            assert_eq!(Selector::of_number(&id(refused)), None, "{refused:?}");
        }
    }

    #[test]
    fn a_window_is_moved_silently_to_a_workspace_in_either_language() {
        assert_eq!(
            move_to_workspace(Syntax::Lua, WINDOW, &Selector::Number(3)).as_deref(),
            Some(
                r#"dispatch hl.dsp.window.move({ workspace = "3", follow = false, window = "address:0x55d0c8f0" })"#
            )
        );
        assert_eq!(
            move_to_workspace(Syntax::Dispatchers, WINDOW, &Selector::Number(3)).as_deref(),
            Some("dispatch movetoworkspacesilent 3,address:0x55d0c8f0")
        );
        let named = Selector::Name("web 2".into());
        assert_eq!(
            move_to_workspace(Syntax::Lua, WINDOW, &named).as_deref(),
            Some(
                r#"dispatch hl.dsp.window.move({ workspace = "name:web 2", follow = false, window = "address:0x55d0c8f0" })"#
            )
        );
        assert_eq!(
            move_to_workspace(Syntax::Dispatchers, WINDOW, &named).as_deref(),
            Some("dispatch movetoworkspacesilent name:web 2,address:0x55d0c8f0")
        );
    }

    #[test]
    fn a_workspace_name_cannot_end_a_lua_string_of_a_move() {
        let name = Selector::Name(r#"a"}); hl.dsp.exit({}); ("#.into());
        assert_eq!(
            move_to_workspace(Syntax::Lua, WINDOW, &name).as_deref(),
            Some(
                r#"dispatch hl.dsp.window.move({ workspace = "name:a\"}); hl.dsp.exit({}); (", follow = false, window = "address:0x55d0c8f0" })"#
            )
        );
    }

    #[test]
    fn a_move_refuses_the_names_no_request_holds() {
        for name in ["a\nb", "a\0b"] {
            for syntax in [Syntax::Lua, Syntax::Dispatchers] {
                assert_eq!(
                    move_to_workspace(syntax, WINDOW, &Selector::Name(name.into())),
                    None,
                    "{name:?}"
                );
            }
        }
        // a comma would end the workspace in the dispatcher's argument, and spaces at the end are
        // trimmed
        for name in ["a,b", "web "] {
            assert_eq!(
                move_to_workspace(Syntax::Dispatchers, WINDOW, &Selector::Name(name.into())),
                None,
                "{name:?}"
            );
            assert!(move_to_workspace(Syntax::Lua, WINDOW, &Selector::Name(name.into())).is_some());
        }
    }

    #[test]
    fn a_window_floats_or_tiles_in_either_language() {
        assert_eq!(
            set_floating(Syntax::Lua, WINDOW, true),
            r#"dispatch hl.dsp.window.float({ action = "enable", window = "address:0x55d0c8f0" })"#
        );
        assert_eq!(
            set_floating(Syntax::Lua, WINDOW, false),
            r#"dispatch hl.dsp.window.float({ action = "disable", window = "address:0x55d0c8f0" })"#
        );
        assert_eq!(
            set_floating(Syntax::Dispatchers, WINDOW, true),
            "dispatch setfloating address:0x55d0c8f0"
        );
        assert_eq!(
            set_floating(Syntax::Dispatchers, WINDOW, false),
            "dispatch settiled address:0x55d0c8f0"
        );
    }

    #[test]
    fn fullscreen_is_set_or_unset_and_a_dispatcher_takes_the_focus_first() {
        assert_eq!(
            set_fullscreen(Syntax::Lua, WINDOW, true),
            [
                r#"dispatch hl.dsp.window.fullscreen({ mode = "fullscreen", action = "set", window = "address:0x55d0c8f0" })"#
            ]
        );
        assert_eq!(
            set_fullscreen(Syntax::Lua, WINDOW, false),
            [
                r#"dispatch hl.dsp.window.fullscreen({ mode = "fullscreen", action = "unset", window = "address:0x55d0c8f0" })"#
            ]
        );
        assert_eq!(
            set_fullscreen(Syntax::Dispatchers, WINDOW, true),
            [
                "dispatch focuswindow address:0x55d0c8f0",
                "dispatch fullscreen 0 set"
            ]
        );
        assert_eq!(
            set_fullscreen(Syntax::Dispatchers, WINDOW, false),
            [
                "dispatch focuswindow address:0x55d0c8f0",
                "dispatch fullscreen 0 unset"
            ]
        );
    }

    #[test]
    fn the_keyboard_layout_is_switched_by_index_on_every_keyboard() {
        assert_eq!(switch_keyboard_layout(1), "switchxkblayout all 1");
    }

    #[test]
    fn a_special_workspace_is_toggled_and_filled_in_either_language() {
        assert_eq!(
            toggle_special(Syntax::Lua, "scratch").as_deref(),
            Some(r#"dispatch hl.dsp.workspace.toggle_special("scratch")"#)
        );
        assert_eq!(
            toggle_special(Syntax::Dispatchers, "scratch").as_deref(),
            Some("dispatch togglespecialworkspace scratch")
        );
        assert_eq!(
            move_to_special(Syntax::Lua, WINDOW, "scratch").as_deref(),
            Some(
                r#"dispatch hl.dsp.window.move({ workspace = "special:scratch", follow = false, window = "address:0x55d0c8f0" })"#
            )
        );
        assert_eq!(
            move_to_special(Syntax::Dispatchers, WINDOW, "scratch").as_deref(),
            Some("dispatch movetoworkspacesilent special:scratch,address:0x55d0c8f0")
        );
    }

    #[test]
    fn a_special_name_is_escaped_for_lua() {
        let name = r#"a"}); hl.dsp.exit({}); ("\"#;
        assert_eq!(
            toggle_special(Syntax::Lua, name).as_deref(),
            Some(r#"dispatch hl.dsp.workspace.toggle_special("a\"}); hl.dsp.exit({}); (\"\\")"#)
        );
        assert_eq!(
            move_to_special(Syntax::Lua, WINDOW, "a\"b").as_deref(),
            Some(
                r#"dispatch hl.dsp.window.move({ workspace = "special:a\"b", follow = false, window = "address:0x55d0c8f0" })"#
            )
        );
    }

    #[test]
    fn a_special_name_no_request_holds_is_refused() {
        for name in ["", "a\nb", "a\rb", "a\0b", "a\tb"] {
            for syntax in [Syntax::Lua, Syntax::Dispatchers] {
                assert_eq!(toggle_special(syntax, name), None, "{name:?}");
                assert_eq!(move_to_special(syntax, WINDOW, name), None, "{name:?}");
            }
        }
        // a dispatcher splits at the comma and trims the argument; Lua holds both
        for name in ["a,b", "a ", " a"] {
            assert_eq!(toggle_special(Syntax::Dispatchers, name), None, "{name:?}");
            assert_eq!(
                move_to_special(Syntax::Dispatchers, WINDOW, name),
                None,
                "{name:?}"
            );
            assert!(toggle_special(Syntax::Lua, name).is_some(), "{name:?}");
            assert!(
                move_to_special(Syntax::Lua, WINDOW, name).is_some(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_dispatcher_is_passed_as_written() {
        assert_eq!(
            dispatch(r#"hl.dsp.exec_cmd("foot")"#),
            r#"dispatch hl.dsp.exec_cmd("foot")"#
        );
        assert_eq!(dispatch("exec foot"), "dispatch exec foot");
    }
}
