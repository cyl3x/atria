//! Element queries over a window's component: the element search and actions of end-to-end tests,
//! behind `ATRIA_TEST_MODE=1`, and the read-only element tree (`tree`), which works without it.
//! Handles live on the UI thread and are used within one request.

use atria_ipc::{Element, ErrorCode, Refusal, Selector, TreeNode};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementRoot};
use std::rc::Rc;

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ItemTreeRc, ParentItemTraversalMode};
use i_slint_core::items::{ComplexText, InputType, Opacity, SimpleText, StyledTextItem, TextInput};
use i_slint_core::window::{PopupWindowLocation, WindowAdapter, WindowInner};
use slint::{ComponentHandle as _, SharedString};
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

/// The popups of a window that are windows of their own, with the element that opened each.
fn open_popups(inner: &WindowInner) -> Vec<OpenPopup> {
    inner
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
        .collect()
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
    let popups = open_popups(inner);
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
            x: finite(f64::from(position.x) + offset.map_or(0.0, |(x, _)| x)),
            y: finite(f64::from(position.y) + offset.map_or(0.0, |(_, y)| y)),
            width: finite(f64::from(size.width)),
            height: finite(f64::from(size.height)),
            opacity: finite(f64::from(handle.computed_opacity())),
            popup: offset.is_some(),
        };
        found.push((element, handle));
    }
    found
}

/// The deepest nesting [`tree`] reports. The wire format nests two JSON levels for each, and
/// readers stop at 128.
const MAX_DEPTH: usize = 48;

/// An element of [`tree`] before it is put under its parent.
struct Flat {
    node: TreeNode,
    parent: Option<usize>,
    depth: usize,
}

/// What the elements of one item share, read once and only when the item holds one.
struct Shared {
    position: i_slint_core::api::LogicalPosition,
    size: (f32, f32),
    visible: bool,
    role: String,
    label: String,
}

impl Shared {
    fn of(item: &ItemRc) -> Self {
        let geometry = item.geometry();
        let role = item.accessible_role();
        let role = (role != AccessibleRole::None).then(|| role_name(role));
        let shows_content = item.downcast::<SimpleText>().is_some()
            || item.downcast::<ComplexText>().is_some()
            || item.downcast::<StyledTextItem>().is_some()
            || item.downcast::<TextInput>().is_some();
        let label = if role.is_some() && !shows_content {
            item.accessible_string_property(AccessibleStringProperty::Label)
                .unwrap_or_default()
        } else {
            SharedString::default()
        };
        Self {
            position: i_slint_core::builtin_functions::item_absolute_position(item.clone()),
            size: (geometry.size.width, geometry.size.height),
            visible: item.is_visible(),
            role: role.unwrap_or_default(),
            label: label.to_string(),
        }
    }
}

/// `value`, or 0 for a NaN or an infinity, which JSON can't carry as a number.
fn finite(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

struct Walk<'a> {
    flat: Vec<Flat>,
    popups: Vec<OpenPopup>,
    origin_of: &'a dyn Fn(&slint::Window) -> Option<(i32, i32)>,
}

impl Walk<'_> {
    /// Adds the elements of `item` as a chain under `parent` and returns the innermost, which the
    /// item's children go under; `parent` for an item with compiler-made elements only. `None`
    /// when the tree is too deep to hold the item, and when there is no `parent` to return.
    fn item(
        &mut self,
        item: &ItemRc,
        parent: Option<usize>,
        offset: (f64, f64),
        opacity: f32,
    ) -> Option<usize> {
        let count = item.element_count()?;
        let mut parent = parent;
        let mut shared: Option<Shared> = None;
        for index in 0..count {
            let infos = item.element_type_names_and_ids(index).unwrap_or_default();
            let mut names = infos.into_iter();
            let (type_name, id) = names.next().unwrap_or_default();
            // the compiler's own items, such as the one an `opacity` adds, have no type
            if type_name.is_empty() {
                continue;
            }
            let depth = parent
                .and_then(|parent| self.flat.get(parent))
                .map_or(0, |parent| parent.depth + 1);
            if depth >= MAX_DEPTH {
                if let Some(parent) = parent.and_then(|parent| self.flat.get_mut(parent)) {
                    parent.node.truncated = true;
                }
                return None;
            }
            let shared = shared.get_or_insert_with(|| Shared::of(item));
            let bases: Vec<String> = names
                .map(|(name, _)| name)
                .filter(|name| !name.is_empty())
                .map(Into::into)
                .collect();
            let layout = match item.element_layout_kind(index).as_deref() {
                Some("h-box") => Some("horizontal"),
                Some("v-box") => Some("vertical"),
                Some("grid") => Some("grid"),
                Some("flex-box") => Some("flexbox"),
                _ => bases.iter().find_map(|base| match base.as_str() {
                    "HorizontalLayout" => Some("horizontal"),
                    "VerticalLayout" => Some("vertical"),
                    "GridLayout" => Some("grid"),
                    "FlexboxLayout" => Some("flexbox"),
                    _ => None,
                }),
            };
            let node = TreeNode {
                type_name: type_name.into(),
                bases,
                id: id.rsplit("::").next().unwrap_or_default().to_owned(),
                layout: layout.map(str::to_owned),
                x: finite(f64::from(shared.position.x) + offset.0),
                y: finite(f64::from(shared.position.y) + offset.1),
                width: finite(f64::from(shared.size.0)),
                height: finite(f64::from(shared.size.1)),
                opacity: finite(f64::from(opacity)),
                visible: shared.visible,
                role: shared.role.clone(),
                label: shared.label.clone(),
                truncated: false,
                children: Vec::new(),
            };
            self.flat.push(Flat {
                node,
                parent,
                depth,
            });
            parent = Some(self.flat.len() - 1);
        }
        parent
    }

    /// Adds `root` and everything below it under `parent`, then the popups that elements of it
    /// opened.
    fn subtree(&mut self, root: &ItemRc, parent: Option<usize>, offset: (f64, f64)) {
        let opacity_of = |item: &ItemRc, above: f32| {
            item.downcast::<Opacity>()
                .map_or(above, |own| above * own.as_pin_ref().opacity())
        };
        let root_opacity = opacity_of(root, 1.0);
        let first = self.item(root, parent, offset, root_opacity);
        if first.is_some() {
            self.popups_of(root, first);
        }
        let mut stack = vec![(root.clone(), first.or(parent), root_opacity)];
        root.visit_descendants(|item| {
            let above = item.parent_item(ParentItemTraversalMode::StopAtPopups);
            while stack.len() > 1 && stack.last().map(|(top, ..)| top) != above.as_ref() {
                stack.pop();
            }
            let Some(&(_, under, above)) = stack.last() else {
                return std::ops::ControlFlow::<()>::Continue(());
            };
            let opacity = opacity_of(item, above);
            let last = self.item(item, under, offset, opacity);
            if last.is_some() {
                self.popups_of(item, last);
            }
            stack.push((item.clone(), last.or(under), opacity));
            std::ops::ControlFlow::Continue(())
        });
    }

    fn popups_of(&mut self, opener: &ItemRc, under: Option<usize>) {
        let origins: Vec<(ItemTreeRc, (f64, f64))> = self
            .popups
            .iter()
            .filter(|popup| popup.opener == *opener)
            .map(|popup| {
                let (x, y) = (self.origin_of)(popup.adapter.window()).unwrap_or_default();
                (popup.content.clone(), (f64::from(x), f64::from(y)))
            })
            .collect();
        for (content, origin) in origins {
            self.subtree(&ItemRc::new_root(content), under, origin);
        }
    }
}

/// The element tree of a window's component with the open popups under the elements that
/// opened them, placed in the window's surface as [`find`] places them. Text and accessible
/// values are left out. `None` when the component has no element information.
pub(crate) fn tree(
    window: &Window,
    origin_of: &dyn Fn(&slint::Window) -> Option<(i32, i32)>,
) -> Option<TreeNode> {
    let root = tree_in(window.instance(), origin_of);
    // reading a label evaluates a binding no frame drew, whose asks no frame will count
    window.settle();
    root
}

/// [`tree`] for a component instance that is no [`Window`].
pub(crate) fn tree_in(
    instance: &ComponentInstance,
    origin_of: &dyn Fn(&slint::Window) -> Option<(i32, i32)>,
) -> Option<TreeNode> {
    let inner = WindowInner::from_pub(instance.window());
    let mut walk = Walk {
        flat: Vec::new(),
        popups: open_popups(inner),
        origin_of,
    };
    walk.subtree(&ItemRc::new_root(inner.component()), None, (0.0, 0.0));
    // a parent comes before its children, so the last element is complete once its turn comes
    let mut flat = walk.flat;
    while let Some(Flat {
        mut node, parent, ..
    }) = flat.pop()
    {
        node.children.reverse();
        match parent {
            Some(parent) => flat.get_mut(parent)?.node.children.push(node),
            None => return Some(node),
        }
    }
    None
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

    const LAYOUT: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        component Wrapped inherits Rectangle {
            height: 20px;
            accessible-role: button;
            accessible-label: "wrapped";
        }
        export component Shown inherits LayerWindow {
            width: 200px;
            height: 80px;
            HorizontalLayout {
                padding: 5px;
                spacing: 3px;
                row := Rectangle { width: 30px; }
                Wrapped { width: 40px; }
                VerticalLayout {
                    Text { text: "secret"; }
                    TextInput { input-type: password; text: "hunter2"; accessible-label: "hunter2"; }
                    Rectangle { opacity: 0.5; Rectangle { width: 4px; height: 4px; } }
                }
            }
        }
    "#;

    fn nodes(node: &TreeNode) -> Vec<&TreeNode> {
        std::iter::once(node)
            .chain(node.children.iter().flat_map(nodes))
            .collect()
    }

    #[test]
    fn the_tree_has_types_ids_layouts_and_the_geometry_the_layout_gave() {
        let window = test_window(LAYOUT);
        let root = tree(&window, &no_popups).unwrap();
        assert_eq!(root.type_name, "LayerWindow");
        let [row] = root.children.as_slice() else {
            panic!("{root:#?}");
        };
        assert_eq!(row.layout.as_deref(), Some("horizontal"));
        let [first, wrapped, column] = row.children.as_slice() else {
            panic!("{row:#?}");
        };
        assert_eq!(
            (first.type_name.as_str(), first.id.as_str()),
            ("Rectangle", "row")
        );
        assert_eq!((first.x, first.width), (5.0, 30.0));
        assert_eq!(
            (wrapped.type_name.as_str(), wrapped.bases.as_slice()),
            ("Wrapped", ["Rectangle".to_owned()].as_slice())
        );
        assert_eq!(wrapped.x, first.x + first.width + 3.0, "spacing");
        assert_eq!(
            (wrapped.role.as_str(), wrapped.label.as_str()),
            ("button", "wrapped")
        );
        assert_eq!(column.layout.as_deref(), Some("vertical"));
        assert_eq!(column.x, wrapped.x + wrapped.width + 3.0);
        assert!(nodes(&root).iter().all(|node| node.visible));
    }

    #[test]
    fn an_opacity_is_inherited_and_the_compilers_own_items_are_not_elements() {
        let window = test_window(LAYOUT);
        let root = tree(&window, &no_popups).unwrap();
        let inner = nodes(&root)
            .into_iter()
            .find(|node| {
                node.type_name == "Rectangle" && node.children.is_empty() && node.opacity < 1.0
            })
            .unwrap();
        assert_eq!(inner.opacity, 0.5);
        assert!(nodes(&root).iter().all(|node| !node.type_name.is_empty()));
    }

    #[test]
    fn a_trees_text_and_labels_of_content_are_never_returned() {
        let window = test_window(LAYOUT);
        let root = tree(&window, &no_popups).unwrap();
        let wire = serde_json::to_string(&root).unwrap();
        assert!(
            !wire.contains("secret") && !wire.contains("hunter2"),
            "{wire}"
        );
        let input = nodes(&root)
            .into_iter()
            .find(|node| node.role == "text-input")
            .unwrap();
        assert_eq!(input.label, "");
    }

    #[test]
    fn a_component_that_inherits_a_layout_is_a_layout() {
        let window = test_window(
            r#"
            import { LayerWindow } from "@atria/lib.slint";
            import { HorizontalBox } from "std-widgets.slint";
            component Row inherits HorizontalLayout {
                in property <string> name;
                Text { text: root.name; }
            }
            component Nested inherits Row { }
            export component Shown inherits LayerWindow {
                VerticalLayout {
                    fact := Row { name: "a"; }
                    Nested { Rectangle { } }
                    HorizontalBox { Rectangle { } }
                    Rectangle { }
                }
            }
            "#,
        );
        let root = tree(&window, &no_popups).unwrap();
        let kinds: Vec<(&str, Option<&str>)> = nodes(&root)
            .into_iter()
            .map(|node| (node.type_name.as_str(), node.layout.as_deref()))
            .collect();
        assert!(kinds.contains(&("Row", Some("horizontal"))), "{kinds:?}");
        assert!(kinds.contains(&("Nested", Some("horizontal"))), "{kinds:?}");
        assert!(
            kinds.contains(&("HorizontalBox", Some("horizontal"))),
            "{kinds:?}"
        );
        assert!(kinds.contains(&("Rectangle", None)), "{kinds:?}");
    }

    #[test]
    fn a_number_json_cannot_carry_is_zero_and_the_answers_still_read_back() {
        let window = test_window(
            r#"
            import { LayerWindow } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                property <float> zero: 0;
                Rectangle {
                    x: 1px / root.zero;
                    opacity: root.zero / root.zero;
                    width: 10px;
                    height: 10px;
                    accessible-role: button;
                }
            }
            "#,
        );
        let root = tree(&window, &no_popups).unwrap();
        let inner = nodes(&root)
            .into_iter()
            .find(|node| node.role == "button")
            .unwrap();
        assert_eq!((inner.x, inner.opacity), (0.0, 0.0));
        let wire = atria_ipc::Response::tree(atria_ipc::Tree {
            windows: vec![atria_ipc::TreeWindow {
                shown: true,
                root: Some(root),
                ..atria_ipc::TreeWindow::default()
            }],
        });
        assert_eq!(
            atria_ipc::Response::from_line(&wire.to_line()).unwrap(),
            wire
        );
        let found: Vec<Element> = find(&window, "test", None, &Selector::default(), &no_popups)
            .into_iter()
            .map(|(element, _)| element)
            .collect();
        assert!(
            found
                .iter()
                .all(|e| e.x.is_finite() && e.opacity.is_finite())
        );
        let wire = atria_ipc::Response::elements(found);
        assert_eq!(
            atria_ipc::Response::from_line(&wire.to_line()).unwrap(),
            wire
        );
    }

    #[test]
    fn a_tree_deeper_than_the_limit_ends_with_a_mark() {
        let mut source = String::from(
            "import { LayerWindow } from \"@atria/lib.slint\";\nexport component Shown inherits LayerWindow {\n",
        );
        for _ in 0..MAX_DEPTH + 10 {
            source.push_str("Rectangle {\n");
        }
        source.push_str(&"}\n".repeat(MAX_DEPTH + 11));
        let root = tree(&test_window(&source), &no_popups).unwrap();
        let all = nodes(&root);
        assert_eq!(all.len(), MAX_DEPTH);
        assert!(all.last().unwrap().truncated);
        assert!(all.iter().rev().skip(1).all(|node| !node.truncated));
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
