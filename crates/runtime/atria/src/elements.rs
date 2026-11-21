//! Element queries for end-to-end tests: Slint's own element search over a window's component,
//! behind `ATRIA_TEST_MODE=1`. Handles live on the UI thread and are used within one request.

use atria_ipc::{Element, ErrorCode, Refusal, Selector};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementRoot};
use std::rc::Rc;

use i_slint_core::item_tree::{ItemRc, ItemTreeRc};
use i_slint_core::items::{InputType, TextInput};
use i_slint_core::window::{PopupWindowLocation, WindowAdapter, WindowInner};
use slint::ComponentHandle as _;
use slint_interpreter::ComponentInstance;

use crate::bridge::Window;

/// The environment variable that puts the shell in test mode.
pub(crate) const TESTING_VARIABLE: &str = "ATRIA_TEST_MODE";

/// Whether the environment asks for test mode.
pub(crate) fn testing_requested() -> bool {
    std::env::var_os(TESTING_VARIABLE).is_some_and(|value| value == "1")
}

/// Why element requests are refused outside test mode.
pub(crate) fn not_testing() -> Refusal {
    Refusal::new(
        ErrorCode::TestingOnly,
        format!("element queries need a shell started with {TESTING_VARIABLE}=1"),
    )
}

/// An element and the handle that acts on it.
pub(crate) type Found = (Element, ElementHandle);

/// What a password field's value is reported as: one bullet for each character, so a test can see
/// that something was typed and never what.
const REDACTED: char = '\u{2022}';

/// Where the password inputs of `window` and its open popups are: window position and size of each.
/// Slint binds a text input's `accessible-value` to its `text` whatever its `input-type` is, so the
/// only way to keep a password out of an element query is to know which elements those are.
fn password_inputs(instance: &ComponentInstance) -> Vec<[f32; 4]> {
    let inner = WindowInner::from_pub(instance.window());
    let mut roots = vec![ItemRc::new_root(inner.component())];
    roots.extend(
        inner
            .active_popups()
            .iter()
            .map(|popup| ItemRc::new_root(popup.component.clone())),
    );
    let mut found = Vec::new();
    for root in roots {
        root.visit_descendants(|item| {
            let is_password = item
                .downcast::<TextInput>()
                .is_some_and(|input| input.as_pin_ref().input_type() == InputType::Password);
            if is_password {
                let geometry = item.geometry();
                let origin = item.map_to_window(geometry.origin);
                found.push([
                    origin.x,
                    origin.y,
                    geometry.size.width,
                    geometry.size.height,
                ]);
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
    }
    found
}

/// An open popup of a window that is a window of its own (an `xdg_popup`).
struct OpenPopup {
    adapter: Rc<dyn WindowAdapter>,
    content: ItemTreeRc,
    opener: ItemRc,
}

/// Appends, for each element Slint's search lists under `root` (a popup's content at the
/// element that opened it), the popup it is in.
fn visit(root: &ItemRc, popup: Option<usize>, popups: &[OpenPopup], tags: &mut Vec<Option<usize>>) {
    let attached = |item: &ItemRc, tags: &mut Vec<Option<usize>>| {
        for (index, open) in popups.iter().enumerate() {
            if open.opener == *item {
                visit(
                    &ItemRc::new_root(open.content.clone()),
                    Some(index),
                    popups,
                    tags,
                );
            }
        }
    };
    attached(root, tags);
    root.visit_descendants(|item| {
        if !item.is_visible() {
            return std::ops::ControlFlow::<()>::Continue(());
        }
        attached(item, tags);
        tags.extend(std::iter::repeat_n(
            popup,
            item.element_count().unwrap_or(0),
        ));
        std::ops::ControlFlow::Continue(())
    });
}

/// Where a popup's content is in the surface of the window it belongs to: for each element
/// Slint's search lists, the origin to add to its position, `None` for an element of the window
/// itself. Slint lists a popup's elements, at the element that opened it, in the popup's own
/// coordinates; `origin_of` says where the platform put a popup in the window's surface.
fn popup_offsets(
    instance: &ComponentInstance,
    origin_of: &dyn Fn(&slint::Window) -> Option<(i32, i32)>,
) -> Vec<Option<(f64, f64)>> {
    let inner = WindowInner::from_pub(instance.window());
    let popups: Vec<OpenPopup> = inner
        .active_popups()
        .iter()
        .filter_map(|record| {
            let PopupWindowLocation::TopLevel(adapter) = &record.location else {
                return None;
            };
            Some(OpenPopup {
                adapter: Rc::clone(adapter),
                content: record.component.clone(),
                opener: record.parent_item.upgrade()?,
            })
        })
        .collect();
    let origin = |index: usize| {
        let (x, y) = popups
            .get(index)
            .and_then(|popup| origin_of(popup.adapter.window()))
            .unwrap_or_default();
        (f64::from(x), f64::from(y))
    };
    let mut tags = Vec::new();
    visit(
        &ItemRc::new_root(inner.component()),
        None,
        &popups,
        &mut tags,
    );
    tags.into_iter().map(|tag| tag.map(origin)).collect()
}

/// The elements of `window` with an accessible role that `selector` keeps, in tree order, next to
/// the handles that act on them. `namespace` and `output` only fill the answer. `origin_of` says
/// where the platform put a popup in the window's surface, to place the popups'
/// elements in the window's surface.
pub(crate) fn find(
    window: &Window,
    namespace: &str,
    output: Option<&str>,
    selector: &Selector,
    origin_of: &dyn Fn(&slint::Window) -> Option<(i32, i32)>,
) -> Vec<Found> {
    let found = find_in(window.instance(), namespace, output, selector, origin_of);
    // reading a label evaluates a binding no frame drew, whose asks no frame will count
    window.settle();
    found
}

/// [`find`] for a component instance that is no [`Window`], such as the built-in error window.
pub(crate) fn find_in(
    instance: &ComponentInstance,
    namespace: &str,
    output: Option<&str>,
    selector: &Selector,
    origin_of: &dyn Fn(&slint::Window) -> Option<(i32, i32)>,
) -> Vec<Found> {
    let mut found = Vec::new();
    let passwords = password_inputs(instance);
    // `query_descendants` matches every descendant already: another `match_descendants` would
    // list an element once per ancestor and miss the root's children
    let listed = instance.root_element().query_descendants().find_all();
    let mut offsets = popup_offsets(instance, origin_of);
    if offsets.len() != listed.len() {
        tracing::debug!(
            offsets = offsets.len(),
            listed = listed.len(),
            "the elements of a window's popups can't be placed"
        );
        offsets = vec![None; listed.len()];
    }
    for (handle, offset) in listed.into_iter().zip(offsets) {
        let Some(role) = handle
            .accessible_role()
            .filter(|role| *role != AccessibleRole::None)
        else {
            continue;
        };
        let role = role_name(role);
        let label = handle.accessible_label().unwrap_or_default();
        let id = handle.accessible_id().unwrap_or_default();
        if selector
            .role
            .as_deref()
            .is_some_and(|wanted| wanted != role)
            || selector
                .label
                .as_deref()
                .is_some_and(|wanted| wanted != label.as_str())
            || selector
                .id
                .as_deref()
                .is_some_and(|wanted| wanted != id.as_str())
        {
            continue;
        }
        let position = handle.absolute_position();
        let size = handle.size();
        let checked = handle
            .accessible_checkable()
            .unwrap_or(false)
            .then(|| handle.accessible_checked().unwrap_or(false));
        let value = handle.accessible_value().unwrap_or_default();
        let value = if passwords.contains(&[position.x, position.y, size.width, size.height]) {
            value.chars().map(|_| REDACTED).collect()
        } else {
            value.to_string()
        };
        let element = Element {
            namespace: namespace.to_owned(),
            output: output.map(str::to_owned),
            role,
            label: label.into(),
            id: id.into(),
            value,
            description: handle.accessible_description().unwrap_or_default().into(),
            placeholder: handle
                .accessible_placeholder_text()
                .unwrap_or_default()
                .into(),
            enabled: handle.accessible_enabled().unwrap_or(true),
            checked,
            x: f64::from(position.x) + offset.map_or(0.0, |(x, _)| x),
            y: f64::from(position.y) + offset.map_or(0.0, |(_, y)| y),
            width: f64::from(size.width),
            height: f64::from(size.height),
            opacity: f64::from(handle.computed_opacity()),
            popup: offset.is_some(),
        };
        found.push((element, handle));
    }
    found
}

/// Slint's role as the kebab-case name of its variant: `TextInput` is `text-input`.
fn role_name(role: AccessibleRole) -> String {
    let mut name = String::new();
    for (index, character) in format!("{role:?}").chars().enumerate() {
        if character.is_ascii_uppercase() {
            if index > 0 {
                name.push('-');
            }
            name.push(character.to_ascii_lowercase());
        } else {
            name.push(character);
        }
    }
    name
}

/// Runs the accessible default action of the only element in `matches`, which `selector` found.
///
/// # Errors
///
/// When `selector` is empty, or when none or several elements match, saying how many.
pub(crate) fn activate(selector: &Selector, matches: &[Found]) -> Result<(), Refusal> {
    if selector.is_empty() {
        return Err(Refusal::new(
            ErrorCode::BadArguments,
            "activate needs an id, a label or a role to name the element",
        ));
    }
    match matches {
        [(_, handle)] => {
            handle.invoke_accessible_default_action();
            Ok(())
        }
        _ => Err(Refusal::new(
            if matches.is_empty() {
                ErrorCode::NotFound
            } else {
                ErrorCode::BadArguments
            },
            format!(
                "{} elements match {}, activate needs exactly one",
                matches.len(),
                describe(selector)
            ),
        )
        .hint("`atria msg elements NAMESPACE --id ID` lists the matches")
        .hint("`--output` picks one instance of a per-output window")),
    }
}

/// The selector's set fields as text: ``id `ok`, label `OK` ``.
fn describe(selector: &Selector) -> String {
    [
        ("id", &selector.id),
        ("label", &selector.label),
        ("role", &selector.role),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.as_ref().map(|value| format!("{name} `{value}`")))
    .collect::<Vec<_>>()
    .join(", ")
}

#[cfg(test)]
mod tests {
    use slint_interpreter::Value;

    use super::*;
    use crate::bridge::tests::window as test_window;

    fn no_popups(_: &slint::Window) -> Option<(i32, i32)> {
        None
    }

    fn label(label: &str) -> Selector {
        Selector {
            label: Some(label.into()),
            ..Selector::default()
        }
    }

    const BUTTONS: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        component Wrapped inherits Rectangle {
            callback act();
            height: 20px;
            accessible-role: button;
            accessible-label: "wrapped";
            accessible-action-default => { root.act(); }
        }
        export component Shown inherits LayerWindow {
            namespace: "buttons";
            out property <int> clicks;
            VerticalLayout {
                Rectangle {
                    height: 20px;
                    accessible-role: button;
                    accessible-label: "once";
                    accessible-id: "first";
                    accessible-action-default => { root.clicks += 1; }
                }
                Rectangle {
                    height: 20px;
                    accessible-role: button;
                    accessible-label: "twice";
                    accessible-action-default => { root.clicks += 10; }
                }
                Rectangle {
                    height: 20px;
                    accessible-role: button;
                    accessible-label: "twice";
                    accessible-action-default => { root.clicks += 100; }
                }
                Wrapped { act => { root.clicks += 1000; } }
                Rectangle { height: 20px; }
                HorizontalLayout {
                    Rectangle {
                        height: 20px;
                        accessible-role: button;
                        accessible-label: "deep";
                        accessible-action-default => { root.clicks += 10000; }
                    }
                }
            }
            Rectangle {
                height: 20px;
                accessible-role: button;
                accessible-label: "top";
                accessible-action-default => { root.clicks += 100000; }
            }
        }
    "#;

    fn clicks(window: &Window) -> Value {
        window.instance().get_property("clicks").unwrap()
    }

    #[test]
    fn a_text_is_found_by_id_with_its_geometry_and_roles_in_tree_order() {
        let window = test_window(
            r#"
            import { LayerWindow } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                width: 200px;
                height: 60px;
                VerticalLayout {
                    TextInput { accessible-role: text-input; accessible-id: "question"; }
                    Text { text: "42"; accessible-role: text; accessible-id: "answer"; }
                }
            }
            "#,
        );
        let by_id = Selector {
            id: Some("answer".into()),
            ..Selector::default()
        };
        let answer = find(&window, "test", None, &by_id, &no_popups);
        let [(answer, _)] = answer.as_slice() else {
            panic!("{:#?}", answer.iter().map(|(e, _)| e).collect::<Vec<_>>());
        };
        assert_eq!(
            (answer.role.as_str(), answer.namespace.as_str()),
            ("text", "test")
        );
        assert!(answer.enabled && answer.checked.is_none());
        assert!(answer.width > 0.0 && answer.height > 0.0, "{answer:?}");
        let roles: Vec<String> = find(&window, "test", None, &Selector::default(), &no_popups)
            .into_iter()
            .map(|(element, _)| element.role)
            .collect();
        assert_eq!(roles, ["text-input", "text"], "in tree order");
    }

    #[test]
    fn a_password_fields_text_is_never_returned() {
        let window = test_window(
            r#"
            import { LayerWindow } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                VerticalLayout {
                    TextInput { input-type: password; text: "hunter2"; }
                    TextInput { text: "visible"; }
                }
            }
            "#,
        );
        let everything = find(&window, "test", None, &Selector::default(), &no_popups);
        let values: Vec<&str> = everything
            .iter()
            .map(|(element, _)| element.value.as_str())
            .collect();
        assert_eq!(
            values,
            ["\u{2022}".repeat(7), "visible".to_owned()],
            "a bullet for each character of the password, the plain field as it is"
        );
        assert!(
            !format!(
                "{:?}",
                everything.iter().map(|(e, _)| e).collect::<Vec<_>>()
            )
            .contains("hunter2")
        );
    }

    #[test]
    fn activating_runs_the_default_action_of_the_one_match() {
        let window = test_window(BUTTONS);
        let once = find(&window, "buttons", None, &label("once"), &no_popups);
        activate(&label("once"), &once).unwrap();
        assert_eq!(clicks(&window), Value::Number(1.0));
    }

    #[test]
    fn every_element_is_listed_once_at_any_depth() {
        let window = test_window(BUTTONS);
        let labels: Vec<String> = find(&window, "buttons", None, &Selector::default(), &no_popups)
            .into_iter()
            .map(|(element, _)| element.label)
            .collect();
        assert_eq!(labels, ["once", "twice", "twice", "wrapped", "deep", "top"]);
        for (name, clicks_after) in [("deep", 10_000.0), ("top", 110_000.0)] {
            let found = find(&window, "buttons", None, &label(name), &no_popups);
            activate(&label(name), &found).unwrap();
            assert_eq!(clicks(&window), Value::Number(clicks_after), "{name}");
        }
    }

    #[test]
    fn a_wrapped_component_is_one_element_and_acts_once() {
        let window = test_window(BUTTONS);
        let wrapped = find(&window, "buttons", None, &label("wrapped"), &no_popups);
        assert_eq!(wrapped.len(), 1);
        activate(&label("wrapped"), &wrapped).unwrap();
        assert_eq!(clicks(&window), Value::Number(1000.0));
    }

    #[test]
    fn several_matches_or_none_are_an_error_that_counts_them() {
        let window = test_window(BUTTONS);
        let twice = find(&window, "buttons", None, &label("twice"), &no_popups);
        let refusal = activate(&label("twice"), &twice).unwrap_err();
        assert_eq!(refusal.code, ErrorCode::BadArguments);
        assert!(
            refusal.message.starts_with("2 elements"),
            "{}",
            refusal.message
        );
        let none = find(&window, "buttons", None, &label("missing"), &no_popups);
        let refusal = activate(&label("missing"), &none).unwrap_err();
        assert_eq!(refusal.code, ErrorCode::NotFound);
        assert!(refusal.message.starts_with("0 elements"));
        assert_eq!(clicks(&window), Value::Number(0.0));
    }

    #[test]
    fn an_id_selects_the_one_element_and_an_empty_selector_activates_nothing() {
        let window = test_window(BUTTONS);
        let by_id = Selector {
            id: Some("first".into()),
            ..Selector::default()
        };
        let found = find(&window, "buttons", None, &by_id, &no_popups);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.label, "once");
        assert_eq!(found[0].0.id, "first");
        activate(&by_id, &found).unwrap();
        assert_eq!(clicks(&window), Value::Number(1.0));
        let empty = Selector::default();
        let everything = find(&window, "buttons", None, &empty, &no_popups);
        let refusal = activate(&empty, &everything).unwrap_err();
        assert_eq!(refusal.code, ErrorCode::BadArguments);
        assert!(refusal.message.contains("needs an id, a label or a role"));
        assert_eq!(clicks(&window), Value::Number(1.0));
    }

    #[test]
    fn a_shell_not_in_test_mode_refuses() {
        assert!(not_testing().message.contains("ATRIA_TEST_MODE=1"));
        assert_eq!(not_testing().code, ErrorCode::TestingOnly);
    }

    #[test]
    fn roles_are_named_in_kebab_case() {
        assert_eq!(role_name(AccessibleRole::Button), "button");
        assert_eq!(role_name(AccessibleRole::TextInput), "text-input");
        assert_eq!(role_name(AccessibleRole::ListItem), "list-item");
    }
}
