//! The `Exec` line of a desktop entry, turned into a program and its arguments.
//!
//! The value is unescaped as a string first (`\s`, `\n`, `\t`, `\r`, `\\`), then split the way the
//! desktop entry specification says: spaces separate arguments, double quotes group, and inside
//! quotes a backslash escapes `"`, `` ` ``, `$` and `\`. No shell is involved, so nothing else is
//! special. Field codes are expanded last, per argument.

use std::path::Path;

/// What the field codes of an `Exec` line stand for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fields<'a> {
    /// `%c`.
    pub(crate) name: &'a str,
    /// `%i`; empty for an entry without an icon.
    pub(crate) icon: &'a str,
    /// `%k`: where the desktop entry is.
    pub(crate) path: &'a Path,
}

/// An argument as written: quotes keep an empty one.
struct Token {
    text: String,
    quoted: bool,
}

/// The arguments `exec` stands for, the program first. Empty for a line without a program.
///
/// `%f %F %u %U`, which stand for files and URLs, are dropped since nothing is passed, as are the
/// deprecated `%d %D %n %N %v %m` and any code the specification doesn't know. `%i` becomes
/// `--icon <icon>` (nothing without an icon), `%c` the name, `%k` the entry's location, `%%` a
/// percent sign.
pub(crate) fn expand(exec: &str, fields: &Fields<'_>) -> Vec<String> {
    let mut arguments = Vec::new();
    for token in split(&unescape(exec)) {
        if token.text == "%i" && !token.quoted {
            if !fields.icon.is_empty() {
                arguments.push("--icon".to_owned());
                arguments.push(fields.icon.to_owned());
            }
            continue;
        }
        let text = substitute(&token.text, fields);
        if !text.is_empty() || token.quoted {
            arguments.push(text);
        }
    }
    arguments
}

/// The name of the program `exec` starts, such as `firefox` for `/usr/bin/firefox %u`.
pub(crate) fn program(exec: &str) -> String {
    let fields = Fields {
        name: "",
        icon: "",
        path: Path::new(""),
    };
    expand(exec, &fields)
        .first()
        .and_then(|program| Path::new(program).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The string escapes of the desktop entry specification; any other backslash stays.
fn unescape(value: &str) -> String {
    let mut text = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('s') => text.push(' '),
            Some('n') => text.push('\n'),
            Some('t') => text.push('\t'),
            Some('r') => text.push('\r'),
            Some('\\') | None => text.push('\\'),
            Some(other) => {
                text.push('\\');
                text.push(other);
            }
        }
    }
    text
}

fn split(line: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current: Option<Token> = None;
    let mut in_quotes = false;
    let mut characters = line.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' => {
                in_quotes = !in_quotes;
                current
                    .get_or_insert_with(|| Token {
                        text: String::new(),
                        quoted: false,
                    })
                    .quoted = true;
            }
            '\\' if in_quotes && matches!(characters.peek(), Some('"' | '`' | '$' | '\\')) => {
                if let Some(escaped) = characters.next() {
                    current
                        .get_or_insert_with(|| Token {
                            text: String::new(),
                            quoted: false,
                        })
                        .text
                        .push(escaped);
                }
            }
            ' ' | '\t' if !in_quotes => tokens.extend(current.take()),
            other => current
                .get_or_insert_with(|| Token {
                    text: String::new(),
                    quoted: false,
                })
                .text
                .push(other),
        }
    }
    tokens.extend(current);
    tokens
}

fn substitute(argument: &str, fields: &Fields<'_>) -> String {
    let mut text = String::with_capacity(argument.len());
    let mut characters = argument.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('%') => text.push('%'),
            Some('c') => text.push_str(fields.name),
            Some('k') => text.push_str(&fields.path.to_string_lossy()),
            // files, URLs, deprecated and unknown codes: nothing
            Some(_) | None => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> Fields<'static> {
        Fields {
            name: "Text Editor",
            icon: "text-editor",
            path: Path::new("/usr/share/applications/editor.desktop"),
        }
    }

    fn expanded(exec: &str) -> Vec<String> {
        expand(exec, &fields())
    }

    #[test]
    fn arguments_are_split_at_spaces() {
        assert_eq!(expanded("editor  --new\t-w"), ["editor", "--new", "-w"]);
    }

    #[test]
    fn quotes_group_and_escape() {
        assert_eq!(
            expanded(r#"editor "my file" "say \\"hi\\" \\$HOME" a"b c"d"#),
            ["editor", "my file", r#"say "hi" $HOME"#, "ab cd"]
        );
    }

    #[test]
    fn the_string_escapes_apply_before_the_quoting() {
        // the file holds four backslashes: one after the string escape, one inside the quotes
        assert_eq!(expanded(r#"editor "a\\\\b""#), [r"editor", r"a\b"]);
        assert_eq!(expanded(r"editor a\sb"), ["editor", "a", "b"]);
    }

    #[test]
    fn an_empty_quoted_argument_stays() {
        assert_eq!(expanded(r#"editor "" x"#), ["editor", "", "x"]);
    }

    #[test]
    fn codes_for_files_and_urls_are_dropped() {
        assert_eq!(expanded("editor %f %F %u %U"), ["editor"]);
        assert_eq!(expanded("editor --open=%u -x"), ["editor", "--open=", "-x"]);
    }

    #[test]
    fn deprecated_and_unknown_codes_are_dropped() {
        assert_eq!(expanded("editor %d %D %n %N %v %m %z a"), ["editor", "a"]);
    }

    #[test]
    fn the_icon_code_becomes_two_arguments() {
        assert_eq!(expanded("editor %i"), ["editor", "--icon", "text-editor"]);
        let without = Fields {
            icon: "",
            ..fields()
        };
        assert_eq!(expand("editor %i x", &without), ["editor", "x"]);
    }

    #[test]
    fn the_name_the_location_and_the_percent_sign_are_filled_in() {
        assert_eq!(
            expanded("editor --name=%c %k 100%%"),
            [
                "editor",
                "--name=Text Editor",
                "/usr/share/applications/editor.desktop",
                "100%"
            ]
        );
    }

    #[test]
    fn the_program_is_the_basename_of_the_first_argument() {
        assert_eq!(program("/usr/bin/firefox %u"), "firefox");
        assert_eq!(program("env FOO=1 app"), "env");
        assert_eq!(program(""), "");
    }

    #[test]
    fn a_backslash_escapes_only_inside_quotes_and_only_what_the_specification_names() {
        assert_eq!(expanded(r"editor a\b"), ["editor", r"a\b"]);
        assert_eq!(expanded(r#"editor "a\b""#), ["editor", r"a\b"]);
        assert_eq!(expanded(r#"editor a\"b c"#), ["editor", r"a\b c"]);
    }
}
