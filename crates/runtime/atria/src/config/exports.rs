//! The globals a config's files export. slint-interpreter reaches only what the compiled file
//! exports, so the generated root re-exports each global that `shell.slint` doesn't already
//! export: a config can declare a global (a script service's) in the file of the widget that uses
//! it, or keep `State`, `Saved` and `Settings` in files of their own.
//!
//! The files read are those `shell.slint` reaches through relative imports and re-exports.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    ops::Range,
    path::{Component, Path, PathBuf},
};

use i_slint_compiler::{
    diagnostics::ByteFormat,
    parser::{self, SyntaxKind, syntax_nodes},
};

use atria_core::{Diagnostic, Place, Severity, Span};

use super::{ENTRY, error, parse_file};

/// What the root re-exports besides `shell.slint`'s exports.
#[derive(Debug, Default)]
pub(super) struct Reexports {
    /// `export { … } from "file";` statements, one per file.
    pub(super) statements: String,
    /// Names that two files declare as different globals: neither is re-exported.
    pub(super) conflicts: Vec<Diagnostic>,
}

struct File {
    path: PathBuf,
    document: syntax_nodes::Document,
}

/// A global a file exports, and where it is declared.
#[derive(Clone)]
struct Declared {
    name: String,
    line: usize,
    column: usize,
    /// The bytes of the declaration.
    span: Range<usize>,
}

/// The re-exports of the globals the files of `dir` export that `shell.slint` doesn't.
pub(super) fn reexports(dir: &Path) -> Reexports {
    // `normalize` can't resolve a leading `..` without the disk: from `../cfg` it would read
    // `cfg/shell.slint` of the work directory
    let absolute = std::path::absolute(dir).map(|dir| normalize(&dir));
    let dir = absolute.as_deref().unwrap_or(dir);
    let files = reachable(dir);
    let Some(entry) = files.first() else {
        return Reexports::default();
    };
    let taken = exported_names(&files, &entry.path, &mut BTreeSet::new());
    let mut found: BTreeMap<String, Vec<(&File, Declared)>> = BTreeMap::new();
    for file in &files {
        for declared in exported_globals(&file.document) {
            if !taken.contains(&declared.name) {
                found
                    .entry(declared.name.clone())
                    .or_default()
                    .push((file, declared));
            }
        }
    }
    let mut reexports = Reexports::default();
    let mut by_file: BTreeMap<&Path, Vec<&str>> = BTreeMap::new();
    for (name, declarations) in &found {
        let [(file, _)] = declarations.as_slice() else {
            reexports.conflicts.push(conflict(name, declarations));
            continue;
        };
        by_file.entry(&file.path).or_default().push(name);
    }
    for (path, names) in by_file {
        let relative = path.strip_prefix(dir).unwrap_or(path);
        let _infallible = writeln!(
            reexports.statements,
            "export {{ {} }} from \"{}\";",
            names.join(", "),
            relative.display()
        );
    }
    reexports
}

/// The `export { … } from "file";` statements that re-export, under names of their own, every
/// component the files export that `shell.slint` doesn't: components no window instantiates,
/// which the compiler checks only as far as the imports go. A compile of just these checks them
/// whole.
pub(super) fn unreached(dir: &Path) -> String {
    let absolute = std::path::absolute(dir).map(|dir| normalize(&dir));
    let dir = absolute.as_deref().unwrap_or(dir);
    let files = reachable(dir);
    let Some(entry) = files.first() else {
        return String::new();
    };
    let taken = exported_names(&files, &entry.path, &mut BTreeSet::new());
    let mut statements = String::new();
    let mut count = 0_usize;
    for file in files.iter().skip(1) {
        let relative = file.path.strip_prefix(dir).unwrap_or(&file.path);
        for declared in exported_components(&file.document) {
            if taken.contains(&declared.name) {
                continue;
            }
            let _infallible = writeln!(
                statements,
                "export {{ {} as __atria_unreached_{count} }} from \"{}\";",
                declared.name,
                relative.display()
            );
            count += 1;
        }
    }
    statements
}

/// The components `document` declares and exports (not globals or interfaces), by their
/// exported names.
fn exported_components(document: &syntax_nodes::Document) -> Vec<Declared> {
    let is_component = |component: &syntax_nodes::Component| {
        component
            .child_token(SyntaxKind::Identifier)
            .is_some_and(|keyword| keyword.text() == "component")
    };
    let declared: Vec<_> = document
        .Component()
        .chain(
            document
                .ExportsList()
                .filter_map(|exports| exports.Component()),
        )
        .filter(is_component)
        .filter_map(|component| {
            Some(Declared {
                name: parser::identifier_text(&component.DeclaredIdentifier())?.to_string(),
                line: 0,
                column: 0,
                span: 0..0,
            })
        })
        .collect();
    let mut exported = Vec::new();
    for exports in document.ExportsList() {
        if exports.ExportModule().is_some() {
            continue;
        }
        if let Some(component) = exports.Component()
            && let Some(name) = parser::identifier_text(&component.DeclaredIdentifier())
            && declared.iter().any(|each| each.name == name.as_str())
        {
            exported.push(Declared {
                name: name.to_string(),
                line: 0,
                column: 0,
                span: 0..0,
            });
        }
        for specifier in exports.ExportSpecifier() {
            let Some(name) = parser::identifier_text(&specifier.ExportIdentifier()) else {
                continue;
            };
            if !declared.iter().any(|each| each.name == name.as_str()) {
                continue;
            }
            let alias = specifier
                .ExportName()
                .and_then(|alias| parser::identifier_text(&alias));
            exported.push(Declared {
                name: alias.map_or_else(|| name.to_string(), |alias| alias.to_string()),
                line: 0,
                column: 0,
                span: 0..0,
            });
        }
    }
    exported
}

fn conflict(name: &str, declarations: &[(&File, Declared)]) -> Diagnostic {
    let place =
        |(file, declared): &(&File, Declared)| format!("{}:{}", file.path.display(), declared.line);
    let Some((first_file, first)) = declarations.first() else {
        return Diagnostic {
            severity: Severity::Warning,
            ..error(format!("the global `{name}` is declared twice"))
        };
    };
    let others: Vec<_> = declarations.iter().skip(1).map(place).collect();
    Diagnostic {
        severity: Severity::Warning,
        code: None,
        primary: Some(Span {
            path: first_file.path.clone(),
            place: Some(Place {
                start: first.span.start,
                end: first.span.end,
                line: first.line,
                column: first.column,
            }),
        }),
        help: None,
        message: format!(
            "the global `{name}` is also declared at {}: neither is re-exported to the runtime \
             (a script can't fill it), so rename one or export one of them from shell.slint",
            others.join(", ")
        ),
    }
}

/// The files `shell.slint` reaches, itself first, each once.
fn reachable(dir: &Path) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let mut pending = vec![normalize(&dir.join(ENTRY))];
    while let Some(path) = pending.pop() {
        if files.iter().any(|file| file.path == path) {
            continue;
        }
        let Some(document) = parse_file(&path) else {
            continue;
        };
        for module in modules(&document) {
            pending.push(resolve(&path, &module));
        }
        files.push(File { path, document });
    }
    files
}

/// The files `document` imports or re-exports from by a relative path, as written.
fn modules(document: &syntax_nodes::Document) -> Vec<String> {
    let imported = document
        .ImportSpecifier()
        .filter_map(|import| import.child_token(SyntaxKind::StringLiteral));
    let exported = document
        .ExportsList()
        .filter_map(|exports| exports.ExportModule())
        .filter_map(|module| module.child_token(SyntaxKind::StringLiteral));
    imported
        .chain(exported)
        .map(|module| module.text().trim_matches('"').to_owned())
        .filter(|module| {
            !module.starts_with('@')
                && Path::new(module)
                    .extension()
                    .is_some_and(|extension| extension == "slint")
        })
        .collect()
}

fn resolve(from: &Path, module: &str) -> PathBuf {
    normalize(&from.parent().unwrap_or(Path::new("")).join(module))
}

/// `path` without `.` and `..` components, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// Every name the file at `path` exports, whatever it is, `export * from` included.
fn exported_names(files: &[File], path: &Path, seen: &mut BTreeSet<PathBuf>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if !seen.insert(path.to_owned()) {
        return names;
    }
    let Some(file) = files.iter().find(|file| file.path == path) else {
        return names;
    };
    for exports in file.document.ExportsList() {
        if let Some(module) = exports.ExportModule()
            && module.child_token(SyntaxKind::Star).is_some()
        {
            let target = module
                .child_token(SyntaxKind::StringLiteral)
                .map(|module| resolve(path, module.text().trim_matches('"')));
            if let Some(target) = target {
                names.extend(exported_names(files, &target, seen));
            }
            continue;
        }
        for specifier in exports.ExportSpecifier() {
            let name = match specifier.ExportName() {
                Some(alias) => parser::identifier_text(&alias),
                None => parser::identifier_text(&specifier.ExportIdentifier()),
            };
            names.extend(name.map(|name| name.to_string()));
        }
        let declared = exports
            .Component()
            .map(|component| component.DeclaredIdentifier())
            .into_iter()
            .chain(
                exports
                    .StructDeclaration()
                    .map(|item| item.DeclaredIdentifier()),
            )
            .chain(
                exports
                    .EnumDeclaration()
                    .map(|item| item.DeclaredIdentifier()),
            );
        for identifier in declared {
            names.extend(parser::identifier_text(&identifier).map(|name| name.to_string()));
        }
    }
    names
}

/// The globals `document` exports itself, by their exported names.
fn exported_globals(document: &syntax_nodes::Document) -> Vec<Declared> {
    let declared: Vec<_> = document
        .Component()
        .chain(
            document
                .ExportsList()
                .filter_map(|exports| exports.Component()),
        )
        .filter(|component| {
            component
                .child_token(SyntaxKind::Identifier)
                .is_some_and(|keyword| keyword.text() == "global")
        })
        .filter_map(|component| {
            let name = parser::identifier_text(&component.DeclaredIdentifier())?;
            let range = component.text_range();
            let (line, column) = component
                .source_file
                .line_column(usize::from(range.start()), ByteFormat::Utf8);
            Some(Declared {
                name: name.to_string(),
                line,
                column,
                span: usize::from(range.start())..usize::from(range.end()),
            })
        })
        .collect();
    let mut exported = Vec::new();
    for exports in document.ExportsList() {
        if exports.ExportModule().is_some() {
            continue;
        }
        if let Some(component) = exports.Component()
            && let Some(name) = parser::identifier_text(&component.DeclaredIdentifier())
            && let Some(global) = declared.iter().find(|global| global.name == name.as_str())
        {
            exported.push(global.clone());
        }
        for specifier in exports.ExportSpecifier() {
            let Some(name) = parser::identifier_text(&specifier.ExportIdentifier()) else {
                continue;
            };
            let Some(global) = declared.iter().find(|global| global.name == name.as_str()) else {
                continue;
            };
            let alias = specifier
                .ExportName()
                .and_then(|alias| parser::identifier_text(&alias));
            exported.push(Declared {
                name: alias.map_or_else(|| global.name.clone(), |alias| alias.to_string()),
                ..global.clone()
            });
        }
    }
    exported
}
