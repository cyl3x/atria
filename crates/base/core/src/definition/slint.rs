//! The `.slint` text of a global: its types, the global with its properties, callbacks, asks and
//! activity probes, and its activities' elements.

use std::fmt::Write as _;
use std::time::Duration;

use super::{
    ActionDef, ActivityDef, FunctionDef, GlobalDef, Join, ParameterDef, PropertyDef, RateAskDef,
    Value, shape,
};
use crate::actor::ActionKind;

const HEADER: &str = "\
// Generated from the Rust types of the service that defines it: change those and regenerate
// with `ATRIA_TEST_BLESS=1 cargo test`. Edits here are overwritten.
//
// A service runs while a loaded window uses its global. A counting window is a shown window or a
// `Logic` window, and while the session is locked a lock window or a `Logic` window: what its
// bindings read, ask and place is what the service works for (see docs/guide/concepts.md,
// \"Counting windows\").
";

/// The width of a doc line's text, past `indent` and `/// `.
const DOC_WIDTH: usize = 100;

/// A paragraph being reflowed: its words, and the spaces its first and following lines start with.
struct Paragraph {
    first: usize,
    rest: usize,
    text: String,
}

/// The width of a list marker (`- `, `* `, `1. `) a line starts with, when it does.
fn marker_width(text: &str) -> Option<usize> {
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    let after = text.get(digits..)?;
    let width = if digits > 0 {
        after.strip_prefix(". ").map(|_| digits + 2)
    } else {
        text.strip_prefix("- ")
            .or_else(|| text.strip_prefix("* "))
            .map(|_| 2)
    };
    width.filter(|_| !text.trim_end().is_empty())
}

/// The words of `text`, split at spaces outside code spans.
fn words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let (mut start, mut in_code) = (0, false);
    for (at, ch) in text.char_indices() {
        match ch {
            '`' => in_code = !in_code,
            ' ' if !in_code => {
                if let Some(word) = text.get(start..at).filter(|word| !word.is_empty()) {
                    words.push(word);
                }
                start = at + 1;
            }
            _ => {}
        }
    }
    if let Some(word) = text.get(start..).filter(|word| !word.is_empty()) {
        words.push(word);
    }
    words
}

fn flush(out: &mut String, indent: &str, paragraph: Option<Paragraph>) {
    let Some(paragraph) = paragraph else {
        return;
    };
    let mut line = String::new();
    let mut lead = paragraph.first;
    let widest =
        DOC_WIDTH.saturating_sub(indent.len() + "/// ".len() + paragraph.first.max(paragraph.rest));
    // a code span wider than a line is broken at its own spaces: it can't fit anywhere
    let pieces = words(&paragraph.text).into_iter().flat_map(|word| {
        if word.len() > widest {
            word.split(' ').collect::<Vec<_>>()
        } else {
            vec![word]
        }
    });
    for word in pieces {
        let room = DOC_WIDTH.saturating_sub(indent.len() + "/// ".len() + lead);
        if !line.is_empty() && line.len() + 1 + word.len() > room {
            push_doc_line(out, indent, lead, &line);
            line.clear();
            lead = paragraph.rest;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    push_doc_line(out, indent, lead, &line);
}

fn push_doc_line(out: &mut String, indent: &str, lead: usize, line: &str) {
    out.push_str(indent);
    out.push_str("/// ");
    out.extend(std::iter::repeat_n(' ', lead));
    out.push_str(line);
    out.push('\n');
}

/// Writes `doc` as `///` lines, each after `indent`: a paragraph (lines up to a blank one or a
/// list item) is reflowed to 100 columns at spaces outside code spans, a list item's following
/// lines are indented under its text, and a fenced block is kept as written.
pub(super) fn doc_lines(out: &mut String, indent: &str, doc: &str) {
    let mut paragraph: Option<Paragraph> = None;
    let mut fenced = false;
    for line in doc.lines() {
        let text = line.trim_start_matches(' ');
        let lead = line.len() - text.len();
        if fenced || text.starts_with("```") {
            flush(out, indent, paragraph.take());
            if text.starts_with("```") {
                fenced = !fenced;
            }
            out.extend([indent, "/// ", line, "\n"]);
        } else if text.is_empty() {
            flush(out, indent, paragraph.take());
            out.extend([indent, "///\n"]);
        } else if let Some(width) = marker_width(text) {
            flush(out, indent, paragraph.take());
            paragraph = Some(Paragraph {
                first: lead,
                rest: lead + width,
                text: text.to_owned(),
            });
        } else if let Some(open) = paragraph
            .as_mut()
            .filter(|open| lead > 0 || open.first == 0)
        {
            open.text.push(' ');
            open.text.push_str(text);
        } else {
            flush(out, indent, paragraph.take());
            paragraph = Some(Paragraph {
                first: lead,
                rest: lead,
                text: text.to_owned(),
            });
        }
    }
    flush(out, indent, paragraph);
}

/// Starts the declaration of a `kind` (`struct` or `enum`) called `name`, after the `///` lines
/// of `doc`.
pub fn begin(kind: &str, doc: &str, name: &str) -> String {
    let mut text = String::new();
    doc_lines(&mut text, "", doc);
    text.extend(["export ", kind, " ", name, " {\n"]);
    text
}

/// Writes a struct field, after a `//` line for `note`.
pub fn struct_field(out: &mut String, note: Option<&str>, doc: &str, name: &str, ty: &str) {
    if let Some(note) = note {
        out.extend(["    // ", note, "\n"]);
    }
    doc_lines(out, "    ", doc);
    out.extend(["    ", name, ": ", ty, ",\n"]);
}

/// Writes an enum variant.
pub fn enum_variant(out: &mut String, doc: &str, name: &str) {
    doc_lines(out, "    ", doc);
    out.extend(["    ", name, ",\n"]);
}

/// An interval as a doc says it: `2 s`, `250 ms`.
fn interval(interval: Duration) -> String {
    let millis = interval.as_millis();
    if millis.is_multiple_of(1000) {
        format!("{} s", millis / 1000)
    } else {
        format!("{millis} ms")
    }
}

/// A member of the global: its doc, then its declaration.
fn member(out: &mut String, doc: &str, declaration: &str) {
    doc_lines(out, "    ", doc);
    out.push_str("    ");
    out.push_str(declaration);
    out.push('\n');
}

fn arguments<'a>(arguments: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    arguments
        .map(|(name, ty)| format!("{name}: {ty}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The declaration `head(arguments)tail` of a member, with an argument a line when it would run
/// past 100 columns.
fn signature<'a>(
    head: &str,
    listed: impl Iterator<Item = (&'a str, &'a str)> + Clone,
    tail: &str,
) -> String {
    let one_line = format!("{head}({}){tail}", arguments(listed.clone()));
    if "    ".len() + one_line.len() <= 100 {
        return one_line;
    }
    let lines: Vec<String> = listed
        .map(|(name, ty)| format!("        {name}: {ty}"))
        .collect();
    format!("{head}(\n{}\n    ){tail}", lines.join(",\n"))
}

fn argument_list(arguments: &[super::Argument]) -> impl Iterator<Item = (&str, &str)> + Clone {
    arguments
        .iter()
        .map(|argument| (argument.name, argument.slint_type.as_ref()))
}

fn property_doc(index: usize, property: &PropertyDef) -> String {
    let mut doc = property.doc.to_string();
    let Some(read) = property.read else {
        return doc;
    };
    // the `has-…` property shares its field's read, and its field's doc says how it is read
    if read.property.index == index {
        match read.rate {
            Some(rate) => {
                let _infallible = write!(
                    doc,
                    "\n\nRead every {} while a counting window reads it, or at the shortest \
                     interval a binding asks with `{}(interval)`.",
                    interval(rate.default),
                    rate.ask
                );
            }
            None => doc.push_str("\n\nKept current only while a counting window reads it."),
        }
    }
    doc
}

fn join_doc(parameter: &ParameterDef) -> String {
    let join = match parameter.join {
        Join::Min => "Elements in several windows join at the smallest.",
        Join::Max => "Elements in several windows join at the largest.",
        Join::Union => "Elements in several windows join into one list, each value once.",
        Join::Any => "Elements in several windows join: true when any of them is.",
    };
    format!("{} {join}", parameter.doc)
}

/// The Slint literal of `value`, of the Slint type `ty`; `None` for Slint's own default (zero,
/// empty, false) and for what has no literal here (structs, images).
fn literal(value: &Value, ty: &str) -> Option<String> {
    match value {
        Value::Bool(false) | Value::Image(_) | Value::Struct(_) => None,
        Value::Bool(true) => Some("true".into()),
        Value::Number(number) if *number == 0.0 => None,
        Value::Number(number) => {
            let text = match shape::integral(*number) {
                Some(integer) => integer.to_string(),
                None => number.to_string(),
            };
            Some(if ty == "duration" {
                format!("{text}ms")
            } else {
                text
            })
        }
        Value::String(text) if text.is_empty() => None,
        Value::String(text) => {
            let escaped = text
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n");
            Some(format!("\"{escaped}\""))
        }
        Value::List(items) if items.is_empty() => None,
        Value::List(items) => {
            let item_type = ty
                .strip_prefix('[')
                .and_then(|inner| inner.strip_suffix(']'))
                .unwrap_or(ty);
            let items: Option<Vec<String>> = items
                .iter()
                .map(|item| literal(item, item_type).or_else(|| zero(item)))
                .collect();
            Some(format!("[{}]", items?.join(", ")))
        }
        Value::Enum { name, variant } => Some(format!("{name}.{variant}")),
    }
}

/// The literal of a list item that is Slint's default, which [`literal`] leaves out.
fn zero(value: &Value) -> Option<String> {
    match value {
        Value::Bool(false) => Some("false".into()),
        Value::Number(_) => Some("0".into()),
        Value::String(_) => Some("\"\"".into()),
        _ => None,
    }
}

/// The events, each with the callback a window declares to get it.
fn events_doc(global: &GlobalDef) -> String {
    let mut doc = String::from("A window gets these events by declaring their callbacks:");
    for event in &global.events {
        let arguments = arguments(argument_list(&event.arguments));
        let _infallible = write!(doc, "\n\n- `callback {}({arguments});`\n", event.callback);
        for line in event.doc.lines() {
            doc.push('\n');
            if !line.is_empty() {
                doc.extend(["  ", line]);
            }
        }
    }
    doc
}

/// What a query answers while its answer is pending, in a doc's words.
fn pending_doc(value: &Value, ty: &str) -> String {
    match value {
        Value::List(items) if items.is_empty() => "an empty list".into(),
        Value::Struct(fields) => {
            let set: Vec<String> = fields
                .iter()
                .filter_map(|(name, field)| Some(format!("`{name}: {}`", literal(field, "")?)))
                .collect();
            if set.is_empty() {
                "one whose fields are all zero, empty or false".into()
            } else {
                format!(
                    "one with {}, its other fields zero, empty or false",
                    set.join(", ")
                )
            }
        }
        other => match literal(other, ty).or_else(|| zero(other)) {
            Some(literal) => format!("`{literal}`"),
            None => "the empty value of its type".into(),
        },
    }
}

/// The file of `global`.
pub(super) fn source(global: &GlobalDef) -> String {
    let mut out = String::from(HEADER);
    for (name, file) in global.declarations.imports() {
        out.push('\n');
        let _infallible = writeln!(out, "import {{ {name} }} from \"{file}\";");
    }
    for text in global.declarations.texts() {
        out.push('\n');
        out.push_str(text);
        out.push('\n');
    }
    out.push('\n');
    let mut doc = global.doc.to_owned();
    if !global.events.is_empty() {
        if !doc.is_empty() {
            doc.push_str("\n\n");
        }
        doc.push_str(&events_doc(global));
    }
    doc_lines(&mut out, "", &doc);
    out.extend(["export global ", global.name, " {\n"]);
    properties_and_callbacks(&mut out, global);
    queries(&mut out, global);
    out.push_str("}\n");
    for activity in &global.activities {
        element(&mut out, global.name, activity);
    }
    out
}

fn properties_and_callbacks(out: &mut String, global: &GlobalDef) {
    for (index, property) in global.properties.iter().enumerate() {
        member(
            out,
            &property_doc(index, property),
            &format!("in property <{}> {};", property.slint_type, property.name),
        );
    }
    for action in &global.actions {
        let head = format!("callback {}", action.name);
        member(
            out,
            &action_doc(action),
            &signature(&head, argument_list(&action.arguments), ";"),
        );
    }
}

/// An action's doc, with what kind it is: a setter on its target, or a command.
fn action_doc(action: &ActionDef) -> String {
    match action.kind {
        ActionKind::Command { .. } => format!("{}\n\nA command.", action.doc),
        ActionKind::Setter => {
            let target: Vec<String> = action
                .target
                .iter()
                .filter_map(|at| action.arguments.get(*at))
                .map(|argument| format!("`{}`", argument.name))
                .collect();
            if target.is_empty() {
                format!("{}\n\nA setter.", action.doc)
            } else {
                format!("{}\n\nA setter on {}.", action.doc, target.join(" and "))
            }
        }
    }
}

/// A function's doc, with what a call of it does beyond answering.
fn function_doc(function: &FunctionDef, global: &GlobalDef) -> String {
    let mut doc = function.doc.to_owned();
    if function.over_state {
        doc.push_str(
            "\n\nAnswered at once from the service's latest state: a binding that calls this \
             runs again at every new state.",
        );
    }
    let reads: Vec<String> = function
        .reads
        .iter()
        .filter_map(|read| global.properties.get(read.index))
        .map(|property| format!("`{}`", property.name))
        .collect();
    if !reads.is_empty() {
        let _infallible = write!(
            doc,
            "\n\nA counting window that calls this reads {} too.",
            reads.join(", ")
        );
    }
    doc
}

/// The pure callbacks: rate asks, functions, asks, their attempts, activity
/// probes.
fn queries(out: &mut String, global: &GlobalDef) {
    for rate in &global.rates {
        let property = global
            .properties
            .get(rate.property.index)
            .map_or("", |property| property.name);
        let doc = format!(
            "`{property}`, read at least every `interval` while the window counts, and the same \
             value as the property: every reader sees it at the shortest interval asked. An \
             interval of 0 asks nothing; one under {} reads every {}.",
            interval(RateAskDef::FLOOR),
            interval(RateAskDef::FLOOR)
        );
        member(
            out,
            &doc,
            &format!(
                "pure callback {}(interval: duration) -> {};",
                rate.name, rate.returns
            ),
        );
    }
    for function in &global.functions {
        let doc = function_doc(function, global);
        let head = format!("pure callback {}", function.name);
        let tail = format!(" -> {};", function.returns);
        member(
            out,
            &doc,
            &signature(&head, argument_list(&function.arguments), &tail),
        );
    }
    for query in &global.queries {
        let doc = format!(
            "{}\n\nThe answer arrives later: until it does, this returns {}. A binding that calls \
             this asks while its window counts, and runs again when the answer changes. A call that \
             an `||`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as \
             `Global.query(…) && !other` does.",
            query.doc,
            pending_doc(&query.pending_value(), &query.returns)
        );
        let head = format!("pure callback {}", query.name);
        let tail = format!(" -> {};", query.returns);
        member(
            out,
            &doc,
            &signature(&head, argument_list(&query.arguments), &tail),
        );
    }
    attempts(out, global);
    for activity in &global.activities {
        let parameters = activity
            .parameters
            .iter()
            .map(|parameter| (parameter.name, parameter.slint_type.as_ref()));
        member(
            out,
            &format!("Used by `{}`; not for configs.", activity.element),
            &signature(
                &format!("pure callback {}", activity.callback),
                parameters,
                " -> bool;",
            ),
        );
    }
}

/// The attempt callbacks of the global's actions and queries.
fn attempts(out: &mut String, global: &GlobalDef) {
    let Some(types) = &global.attempts else {
        return;
    };
    let returns = format!(" -> {};", types.attempt_type);
    for action in &global.actions {
        let Some(attempt) = action.attempt else {
            continue;
        };
        let target: Vec<(&str, &str)> = attempt
            .target
            .iter()
            .filter_map(|at| action.arguments.get(*at))
            .map(|argument| (argument.name, argument.slint_type.as_ref()))
            .collect();
        let doc = format!(
            "How the latest `{}` {} went, as any window, key binding and `atria msg` made it: \
             `idle` while nothing was called or after it ended and nothing watched it, `waiting` \
             while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. \
             It holds nothing in the config, so rows made again lose nothing. A call that asks for \
             what is already under way joins it.",
            action.name,
            if target.is_empty() {
                "call".to_owned()
            } else {
                format!(
                    "call on this {}",
                    target
                        .iter()
                        .map(|(name, _)| *name)
                        .collect::<Vec<_>>()
                        .join(" and ")
                )
            }
        );
        member(
            out,
            &doc,
            &signature(
                &format!("pure callback {}", attempt.callback),
                target.iter().copied(),
                &returns,
            ),
        );
    }
    for function in &global.functions {
        let Some(attempt) = function.attempt else {
            continue;
        };
        let doc = format!(
            "How the answer of `{}` with the same arguments is, worked out from the state in the \
             frame that asks: `busy` while the state doesn't hold what it needs yet, `done`, or \
             `failed` with the `failure`. A binding that calls this runs again at every new state.",
            function.name
        );
        member(
            out,
            &doc,
            &signature(
                &format!("pure callback {attempt}"),
                argument_list(&function.arguments),
                &returns,
            ),
        );
    }
    for query in &global.queries {
        let Some(attempt) = query.attempt else {
            continue;
        };
        let doc = format!(
            "How the answer of `{}` with the same arguments is: `waiting` while the service is \
             unavailable, `busy` until it is answered, then `done`, or `failed` with the \
             `failure`. Calling this asks the query too.",
            query.name
        );
        member(
            out,
            &doc,
            &signature(
                &format!("pure callback {attempt}"),
                argument_list(&query.arguments),
                &returns,
            ),
        );
    }
}

/// The element of `activity`, whose probe is a pure callback of the global `global`.
fn element(out: &mut String, global: &str, activity: &ActivityDef) {
    let mut doc = format!(
        "{}\n\nIt acts while it exists in a counting window.",
        activity.doc
    );
    if !activity.parameters.is_empty() {
        doc.push_str(" Elements in several windows are joined per parameter.");
    }
    if activity.logic_only {
        doc.push_str(
            "\n\nPlace it in a `Logic` window: it must work while no layer window is shown, \
             and an `if` in a hidden layer window doesn't update.",
        );
    }
    out.push('\n');
    doc_lines(out, "", &doc);
    out.extend(["export component ", activity.element, " {\n"]);
    for parameter in &activity.parameters {
        let default = literal(&parameter.default, &parameter.slint_type)
            .map_or_else(String::new, |literal| format!(": {literal}"));
        member(
            out,
            &join_doc(parameter),
            &format!(
                "in property <{}> {}{default};",
                parameter.slint_type, parameter.name
            ),
        );
    }
    let names: Vec<&str> = activity
        .parameters
        .iter()
        .map(|parameter| parameter.name)
        .collect();
    // without the change handler the compiler drops the unused property, and the probe is
    // never called
    let _infallible = write!(
        out,
        "    property <bool> active: {global}.{}({});\n    changed active => {{}}\n}}\n",
        activity.callback,
        names.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_doc_line_is_wrapped_at_a_space() {
        let mut out = String::new();
        let word = "word ".repeat(30);
        doc_lines(&mut out, "    ", word.trim_end());
        assert!(out.lines().all(|line| line.len() <= 100), "{out}");
        assert_eq!(out.lines().count(), 2);
        let mut empty = String::new();
        doc_lines(&mut empty, "", "a\n\nb");
        assert_eq!(empty, "/// a\n///\n/// b\n");
    }

    #[test]
    fn a_code_span_wider_than_a_line_is_broken_at_its_spaces_and_a_fitting_one_moves_down() {
        let mut out = String::new();
        let span = format!("`{}`", "word ".repeat(30).trim_end());
        doc_lines(&mut out, "", &format!("before {span} after"));
        assert!(out.lines().all(|line| line.len() <= 100), "{out}");
        let mut moved = String::new();
        let fitting = format!("`{}`", "ab ".repeat(20).trim_end());
        doc_lines(
            &mut moved,
            "",
            &format!("{} {fitting}", "word ".repeat(10).trim_end()),
        );
        assert_eq!(moved.lines().count(), 2, "{moved}");
        assert!(moved.lines().nth(1).unwrap().contains(&fitting), "{moved}");
    }

    #[test]
    fn a_wrapped_doc_line_keeps_its_hanging_indent() {
        let mut out = String::new();
        let item = format!("  {}", "word ".repeat(30));
        doc_lines(&mut out, "", item.trim_end());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2, "{out}");
        assert!(
            lines.iter().all(|line| line.starts_with("///   word")),
            "{out}"
        );
        assert!(lines.iter().all(|line| line.len() <= 100), "{out}");
    }

    #[test]
    fn a_paragraph_is_reflowed_and_a_list_item_keeps_its_own_lines() {
        let mut out = String::new();
        doc_lines(
            &mut out,
            "",
            "one two\nthree `a b`\n\n- item `x y`\n  goes on\n- next\n```slint\n  a  b\n```",
        );
        assert_eq!(
            out,
            "/// one two three `a b`\n///\n/// - item `x y` goes on\n/// - next\n/// ```slint\n///   a  b\n/// ```\n"
        );
        let mut wide = String::new();
        let item = format!("- {}", "word ".repeat(30));
        doc_lines(&mut wide, "", item.trim_end());
        let lines: Vec<&str> = wide.lines().collect();
        assert!(lines.iter().all(|line| line.len() <= 100), "{wide}");
        assert!(
            lines
                .iter()
                .skip(1)
                .all(|line| line.starts_with("///   word")),
            "{wide}"
        );
    }

    #[test]
    fn a_long_signature_takes_an_argument_a_line() {
        let short = [("id", "string")];
        assert_eq!(
            signature("callback open", short.into_iter(), ";"),
            "callback open(id: string);"
        );
        let long = [
            ("device-id", "string"),
            ("ssid", "string"),
            ("password", "string"),
        ];
        let wrapped = signature(
            "pure callback a-name-long-enough-to-wrap-the-arguments",
            long.into_iter(),
            " -> NetworkTraffic;",
        );
        let lines: Vec<&str> = wrapped.lines().collect();
        assert_eq!(
            lines,
            [
                "pure callback a-name-long-enough-to-wrap-the-arguments(",
                "        device-id: string,",
                "        ssid: string,",
                "        password: string",
                "    ) -> NetworkTraffic;",
            ]
        );
    }

    #[test]
    fn the_pending_doc_names_the_pending_value() {
        let pending = Value::record([("pending", Value::Bool(true)), ("rate", Value::Number(0.0))]);
        assert_eq!(
            pending_doc(&pending, "Traffic"),
            "one with `pending: true`, its other fields zero, empty or false"
        );
        assert_eq!(
            pending_doc(&Value::List(Vec::new()), "[int]"),
            "an empty list"
        );
        assert_eq!(pending_doc(&Value::from(""), "string"), "`\"\"`");
        assert_eq!(pending_doc(&Value::Number(0.0), "int"), "`0`");
    }

    #[test]
    fn literals_leave_out_slints_defaults() {
        assert_eq!(literal(&Value::Number(0.0), "int"), None);
        assert_eq!(literal(&Value::Number(50.0), "int").as_deref(), Some("50"));
        assert_eq!(
            literal(&Value::Number(0.5), "float").as_deref(),
            Some("0.5")
        );
        assert_eq!(
            literal(&Value::Number(1500.0), "duration").as_deref(),
            Some("1500ms")
        );
        assert_eq!(
            literal(&Value::from("a \"b\"\\"), "string").as_deref(),
            Some(r#""a \"b\"\\""#)
        );
        assert_eq!(literal(&Value::from(""), "string"), None);
        assert_eq!(
            literal(&Value::variant("SampleLevel", "loud"), "SampleLevel").as_deref(),
            Some("SampleLevel.loud")
        );
        assert_eq!(
            literal(
                &Value::List(vec![Value::Number(0.0), Value::Number(250.0)]),
                "[duration]"
            )
            .as_deref(),
            Some("[0, 250ms]")
        );
        assert_eq!(literal(&Value::List(Vec::new()), "[int]"), None);
        assert_eq!(literal(&Value::Bool(false), "bool"), None);
        assert_eq!(literal(&Value::record([]), "Sample"), None);
    }

    #[test]
    fn intervals_read_in_seconds_when_whole() {
        assert_eq!(interval(Duration::from_secs(2)), "2 s");
        assert_eq!(interval(Duration::from_millis(250)), "250 ms");
    }
}
