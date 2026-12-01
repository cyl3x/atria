//! `atria msg tree`: a window's element tree as the shell lays it out, outside test mode too. The
//! config is `e2e/tree`.

use std::process::Command;

use atria_e2e::{Shell, expect, repo};
use atria_ipc::{self as ipc, ErrorCode, Request, Response, Selector, Tree, TreeNode};

use super::SHELL;

const CONFIG: &str = "crates/runtime/atria/tests/e2e/tree";
const WINDOW: &str = "test-tree";

fn ask(namespace: Option<&str>) -> Response {
    ipc::send(&Request::Tree {
        namespace: namespace.map(str::to_owned),
        output: None,
    })
    .expect("an answer")
}

fn tree(namespace: Option<&str>) -> Tree {
    match ask(namespace) {
        Response::Ok {
            tree: Some(tree), ..
        } => *tree,
        other => panic!("expected a tree, got {other:?}"),
    }
}

fn root(tree: &Tree) -> &TreeNode {
    tree.windows
        .iter()
        .find(|window| window.namespace == WINDOW)
        .and_then(|window| window.root.as_ref())
        .expect("the window's elements")
}

fn find<'a>(node: &'a TreeNode, id: &str) -> Option<&'a TreeNode> {
    if node.id == id {
        return Some(node);
    }
    node.children.iter().find_map(|child| find(child, id))
}

/// The row's padding is 6 and its spacing 10, so the rectangles of 40, 50 and 60 sit at 6, 56 and
/// 116 and the column at 186.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_tree_has_the_geometry_the_layout_gave_and_the_nesting_as_declared() {
    let _shell = Shell::start(SHELL, repo(CONFIG));
    let answer = tree(Some(WINDOW));
    let root = root(&answer);
    assert_eq!(root.type_name, "LayerWindow");
    let row = find(root, "row").expect("the row");
    assert_eq!(row.type_name, "HorizontalLayout");
    assert_eq!(row.layout.as_deref(), Some("horizontal"));
    let [first, second, third, column] = row.children.as_slice() else {
        panic!("{row:#?}");
    };
    assert_eq!(first.id, "first");
    assert_eq!(
        (first.type_name.as_str(), first.layout.as_deref()),
        ("Rectangle", None)
    );
    assert_eq!(
        [first, second, third].map(|node| (node.x, node.width)),
        [(6.0, 40.0), (56.0, 50.0), (116.0, 60.0)]
    );
    assert_eq!(second.x - (first.x + first.width), 10.0, "the spacing");
    assert_eq!(third.x - (second.x + second.width), 10.0, "the spacing");
    assert_eq!(first.x - row.x, 6.0, "the padding");
    assert_eq!(column.id, "column");
    assert_eq!(column.layout.as_deref(), Some("vertical"));
    assert_eq!(column.x, 186.0);
    let field = find(column, "secret").expect("the field");
    assert_eq!(field.type_name, "TextInput");
    assert_eq!(
        (field.role.as_str(), field.layout.as_deref()),
        ("text-input", None)
    );
    assert!(field.opacity > 0.0 && field.visible);
}

/// An element in an open popup carries the popup's origin, as `msg elements` reports it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_open_popups_elements_carry_the_popups_origin() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let window = shell.window(WINDOW);
    assert!(
        find(root(&tree(Some(WINDOW))), "inside").is_none(),
        "closed"
    );
    window.id("open").click();
    expect(window.id("inside")).to_be_visible();
    let inside = find(root(&tree(Some(WINDOW))), "inside")
        .expect("the popup's element")
        .clone();
    let element = window.id("inside").element();
    assert!(element.popup);
    assert_eq!((inside.x, inside.y), (element.x, element.y));
    assert_eq!(
        (inside.x, inside.y),
        (30.0, 65.0),
        "the popup's 20,60 and the element's 10,5"
    );
}

fn truncated(node: &TreeNode) -> bool {
    node.truncated || node.children.iter().any(truncated)
}

/// A popup opened by an element below the depth the tree reports is left out: it doesn't take the
/// window's place as the root.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_below_the_depth_limit_does_not_replace_the_windows_tree() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let window = shell.window("test-tree-deep");
    shell.call("show-menus", &[]);
    expect(window.id("shallow")).to_be_visible();
    let answer = tree(Some("test-tree-deep"));
    let root = answer.windows[0].root.as_ref().expect("the elements");
    assert_eq!(root.type_name, "LayerWindow");
    assert!(truncated(root));
}

/// What is typed into a password field is in no part of the tree.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_password_fields_text_is_in_no_part_of_the_tree() {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let window = shell.window(WINDOW);
    expect(&window).to_have_keyboard();
    shell.keyboard().type_text("QJZ");
    assert_eq!(window.id("secret").value(), "\u{2022}".repeat(3), "typed");
    let output = Command::new(SHELL)
        .args(["msg", "tree", WINDOW, "--json"])
        .output()
        .expect("atria msg");
    let json = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && json.contains("TextInput"),
        "{json}"
    );
    // a text that shows the typed text is in the window, and the tree has the text's place only
    assert!(json.contains(r#""role":"text""#), "{json}");
    for typed in ["QJZ", "Q", "J", "Z"] {
        assert!(!json.contains(typed), "{typed} in {json}");
    }
    let text = Command::new(SHELL)
        .args(["msg", "tree", WINDOW])
        .output()
        .expect("atria msg");
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(
        text.contains("HorizontalLayout #row  0,0 300\u{d7}120\n"),
        "{text}"
    );
    assert!(
        text.contains("Rectangle #first button  6,6 40\u{d7}30\n"),
        "{text}"
    );
    assert!(!text.contains('Q'), "{text}");
}

/// A shell not in test mode answers `tree` and still refuses the element queries and actions.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shell_outside_test_mode_answers_tree_and_refuses_the_element_queries() {
    let _shell = Shell::builder(SHELL, repo(CONFIG))
        .env("ATRIA_TEST_MODE", "0")
        .start();
    assert!(find(root(&tree(Some(WINDOW))), "row").is_some());
    for request in [
        Request::Elements {
            namespace: WINDOW.into(),
            selector: Selector::default(),
            output: None,
        },
        Request::Activate {
            namespace: WINDOW.into(),
            selector: Selector {
                id: Some("open".into()),
                ..Selector::default()
            },
            output: None,
        },
    ] {
        match ipc::send(&request).expect("an answer") {
            Response::Error { code, .. } => assert_eq!(code, ErrorCode::TestingOnly),
            other => panic!("{request:?} answered {other:?}"),
        }
    }
}

/// Without a name every window answers, a hidden one without its elements; an unknown name is
/// refused with the windows there are.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn every_window_is_listed_a_hidden_one_without_elements_and_an_unknown_name_is_refused() {
    let _shell = Shell::start(SHELL, repo(CONFIG));
    let all = tree(None);
    let state = |namespace: &str| {
        let window = all
            .windows
            .iter()
            .find(|window| window.namespace == namespace)
            .unwrap_or_else(|| panic!("{namespace} in {all:#?}"));
        (window.shown, window.root.is_some())
    };
    assert_eq!(state(WINDOW), (true, true));
    assert_eq!(state("test-tree-hidden"), (false, false));
    assert_eq!(tree(Some("test-tree-hidden")).windows.len(), 1);
    match ask(Some("test-tre")) {
        Response::Error { code, message, .. } => {
            assert_eq!(code, ErrorCode::NotFound);
            assert!(
                message.contains("`test-tree`") && message.contains("`test-tree-hidden`"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
}
