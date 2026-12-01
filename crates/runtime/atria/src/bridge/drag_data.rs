//! The `DragData` global: what a `data-transfer` carries, read and built in native code, since
//! Slint code has no way to look inside one. Its functions are pure and answer on the UI thread;
//! they hold nothing and allocate only their answer.

use std::path::Path;
use std::rc::Rc;

use i_slint_core::data_transfer::DataTransfer;
use slint::{ModelRc, SharedString, VecModel};
use slint_interpreter::{ComponentInstance, Value};

use super::log_unhandled;

const GLOBAL: &str = "DragData";

type Function = Box<dyn Fn(&[Value]) -> Value>;

/// The text of `data`; empty when it has none.
fn text(data: &DataTransfer) -> SharedString {
    data.plain_text().unwrap_or_default()
}

/// The absolute paths of `data` that are valid text; empty when it has none. A path that isn't
/// valid UTF-8 has no string a config could hand back, so it is left out.
fn paths(data: &DataTransfer) -> Vec<SharedString> {
    data.file_paths()
        .map(|paths| {
            paths
                .filter_map(Path::to_str)
                .map(SharedString::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Data that offers `text`, unless it is empty, and the absolute ones of `paths`: a relative path
/// can't go out as a `text/uri-list` entry.
fn offer(text: SharedString, paths: &[SharedString]) -> DataTransfer {
    let mut data = DataTransfer::default();
    if !text.is_empty() {
        data.set_plain_text(text);
    }
    let mut absolute = paths
        .iter()
        .map(|path| Path::new(path.as_str()))
        .filter(|path| path.is_absolute())
        .peekable();
    if absolute.peek().is_some() {
        data.set_file_paths(absolute);
    }
    data
}

/// A `DragContent` of `text` and `paths`.
fn content(text: SharedString, paths: Vec<SharedString>) -> Value {
    let paths: Vec<Value> = paths.into_iter().map(Value::String).collect();
    Value::Struct(
        [
            ("text".to_owned(), Value::String(text)),
            (
                "paths".to_owned(),
                Value::Model(ModelRc::from(Rc::new(VecModel::from(paths)))),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

/// The text and the paths of a `DragContent`; empty for anything else.
fn fields(value: &Value) -> (SharedString, Vec<SharedString>) {
    let Value::Struct(content) = value else {
        return (SharedString::new(), Vec::new());
    };
    let text = match content.get_field("text") {
        Some(Value::String(text)) => text.clone(),
        _ => SharedString::new(),
    };
    let paths = match content.get_field("paths") {
        Some(Value::Model(model)) => slint::Model::iter(model)
            .filter_map(|value| match value {
                Value::String(path) => Some(path),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    (text, paths)
}

/// Implements the `DragData` global's functions in `instance`, when its config has the global.
pub(super) fn connect(instance: &ComponentInstance) {
    if !instance
        .definition()
        .globals()
        .any(|global| global == GLOBAL)
    {
        return;
    }
    let functions: [(&str, Function); 2] = [
        (
            "read",
            Box::new(|args| match args {
                [Value::DataTransfer(data)] => content(text(data), paths(data)),
                _ => content(SharedString::new(), Vec::new()),
            }),
        ),
        (
            "offer",
            Box::new(|args| {
                let (text, paths) = args.first().map(fields).unwrap_or_default();
                Value::DataTransfer(offer(text, &paths))
            }),
        ),
    ];
    for (name, function) in functions {
        log_unhandled(
            GLOBAL,
            name,
            instance.set_global_callback(GLOBAL, name, function),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::tests::window_with;

    fn strings(list: &[&str]) -> Vec<SharedString> {
        list.iter().map(|path| SharedString::from(*path)).collect()
    }

    #[test]
    fn text_without_paths() {
        let data = offer("hello".into(), &[]);
        assert_eq!(text(&data), "hello");
        assert_eq!(paths(&data), Vec::<SharedString>::new());
    }

    #[test]
    fn paths_without_text() {
        let data = offer(SharedString::new(), &strings(&["/tmp/a", "/tmp/b c"]));
        assert_eq!(text(&data), "");
        assert_eq!(paths(&data), strings(&["/tmp/a", "/tmp/b c"]));
    }

    #[test]
    fn both_in_one_transfer() {
        let data = offer("note".into(), &strings(&["/tmp/a"]));
        assert_eq!(text(&data), "note");
        assert_eq!(paths(&data), strings(&["/tmp/a"]));
    }

    #[test]
    fn an_empty_transfer_has_neither() {
        let data = DataTransfer::default();
        assert_eq!(text(&data), "");
        assert_eq!(paths(&data), Vec::<SharedString>::new());
        assert!(offer(SharedString::new(), &[]).is_empty());
    }

    #[test]
    fn relative_paths_are_dropped() {
        let data = offer(
            SharedString::new(),
            &strings(&["a", "/tmp/b", "./c", "../d"]),
        );
        assert_eq!(paths(&data), strings(&["/tmp/b"]));
        assert!(offer(SharedString::new(), &strings(&["a", "b/c"])).is_empty());
        // the text stays when no path is left
        let data = offer("t".into(), &strings(&["a"]));
        assert_eq!((text(&data), paths(&data)), ("t".into(), Vec::new()));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_no_text_is_left_out() {
        use std::os::unix::ffi::OsStrExt as _;
        let mut data = DataTransfer::default();
        data.set_file_paths([
            Path::new("/tmp/ok"),
            Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff")),
        ]);
        assert_eq!(paths(&data), strings(&["/tmp/ok"]));
    }

    #[test]
    fn a_config_reads_what_it_builds() {
        let window = window_with(
            r#"
            import { LayerWindow, DragData, DragContent } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                out property <string> said: DragData.read(DragData.offer({ text: "hi" })).text;
                out property <[string]> listed: DragData.read(DragData.offer({ paths: ["/a", "b", "/c"] })).paths;
                out property <string> mixed: DragData.read(DragData.offer({ paths: ["/a"] })).text;
                out property <int> none: DragData.read(DragData.offer({ text: "x" })).paths.length;
                out property <DragContent> both: DragData.read(DragData.offer({ text: "t", paths: ["/a"] }));
            }
            "#,
            crate::library::RUNTIME_GLOBALS.to_vec(),
        );
        let instance = window.instance();
        assert_eq!(
            instance.get_property("said").unwrap(),
            Value::String("hi".into())
        );
        let Value::Model(listed) = instance.get_property("listed").unwrap() else {
            panic!("not a list");
        };
        let listed: Vec<Value> = slint::Model::iter(&listed).collect();
        assert_eq!(
            listed,
            vec![Value::String("/a".into()), Value::String("/c".into())]
        );
        assert_eq!(
            instance.get_property("mixed").unwrap(),
            Value::String("".into())
        );
        assert_eq!(instance.get_property("none").unwrap(), Value::Number(0.0));
        let both = instance.get_property("both").unwrap();
        assert_eq!(fields(&both), ("t".into(), strings(&["/a"])));
    }
}
