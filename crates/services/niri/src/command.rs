//! The requests niri takes for the commands of `Compositor` and `Niri`. Each is one line of JSON
//! built from ids niri reported, never from text a config wrote, except `action`, which parses it.

use serde_json::{Value, json};

/// Wraps an action, which niri names by its variant.
fn action(action: &Value) -> String {
    json!({ "Action": action }).to_string()
}

pub(crate) fn focus_window(id: u64) -> String {
    action(&json!({ "FocusWindow": { "id": id } }))
}

pub(crate) fn close_window(id: u64) -> String {
    action(&json!({ "CloseWindow": { "id": id } }))
}

pub(crate) fn focus_workspace(id: u64) -> String {
    action(&json!({ "FocusWorkspace": { "reference": { "Id": id } } }))
}

/// Without following the window: the focus stays where it is.
pub(crate) fn move_window_to_workspace(window: u64, workspace: u64) -> String {
    action(&json!({ "MoveWindowToWorkspace": {
        "window_id": window,
        "reference": { "Id": workspace },
        "focus": false,
    } }))
}

pub(crate) fn set_floating(id: u64, floating: bool) -> String {
    let name = if floating {
        "MoveWindowToFloating"
    } else {
        "MoveWindowToTiling"
    };
    action(&json!({ name: { "id": id } }))
}

pub(crate) fn switch_layout(index: usize) -> String {
    action(&json!({ "SwitchLayout": { "layout": { "Index": index } } }))
}

pub(crate) fn set_overview_open(open: bool) -> String {
    let name = if open {
        "OpenOverview"
    } else {
        "CloseOverview"
    };
    action(&json!({ name: {} }))
}

/// A config's action: the text must be one JSON object, which is re-serialized so that nothing but
/// the action reaches niri. `None` for anything else.
pub(crate) fn config_action(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    value.is_object().then(|| action(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_command_is_one_line_of_json_with_the_ids_niri_reported() {
        assert_eq!(focus_window(3), r#"{"Action":{"FocusWindow":{"id":3}}}"#);
        assert_eq!(close_window(3), r#"{"Action":{"CloseWindow":{"id":3}}}"#);
        assert_eq!(
            focus_workspace(2),
            r#"{"Action":{"FocusWorkspace":{"reference":{"Id":2}}}}"#
        );
        assert_eq!(
            move_window_to_workspace(3, 2),
            r#"{"Action":{"MoveWindowToWorkspace":{"focus":false,"reference":{"Id":2},"window_id":3}}}"#
        );
        assert_eq!(
            set_floating(4, true),
            r#"{"Action":{"MoveWindowToFloating":{"id":4}}}"#
        );
        assert_eq!(
            set_floating(4, false),
            r#"{"Action":{"MoveWindowToTiling":{"id":4}}}"#
        );
        assert_eq!(
            switch_layout(1),
            r#"{"Action":{"SwitchLayout":{"layout":{"Index":1}}}}"#
        );
        assert_eq!(set_overview_open(true), r#"{"Action":{"OpenOverview":{}}}"#);
        assert_eq!(
            set_overview_open(false),
            r#"{"Action":{"CloseOverview":{}}}"#
        );
    }

    #[test]
    fn a_config_action_is_one_json_object() {
        assert_eq!(
            config_action(r#"{"FocusWindowPrevious": {}}"#).as_deref(),
            Some(r#"{"Action":{"FocusWindowPrevious":{}}}"#)
        );
        assert_eq!(
            config_action("{\n  \"Spawn\": {\"command\": [\"foot\"]}\n}").as_deref(),
            Some(r#"{"Action":{"Spawn":{"command":["foot"]}}}"#)
        );
    }

    #[test]
    fn what_is_not_one_json_object_is_refused() {
        for text in [
            "",
            "OpenOverview",
            r#""OpenOverview""#,
            "[]",
            "3",
            "null",
            "{",
            r#"{"OpenOverview":{}} {"Quit":{}}"#,
            "{\"OpenOverview\":{}}\n\"EventStream\"",
            r#"{"OpenOverview":{}}x"#,
        ] {
            assert_eq!(config_action(text), None, "{text:?}");
        }
    }
}
