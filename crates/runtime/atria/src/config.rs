//! Compiling a config directory with slint-interpreter.
//!
//! The compiler gets a generated root that re-exports the config's `shell.slint`, the globals its
//! other files export ([`exports`]), the globals the runtime fills, and the service globals whose
//! files the config imports from: the interpreter reaches only what the main file exports, and a
//! global it doesn't export gets a mangled name nothing can look up. A service's file is parsed
//! only when the config names it.
//!
//! A first load can come in two steps ([`startup_split`]): the windows that show at once compile
//! first, and those that start hidden after the first frame.

mod exports;

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use atria_core::{Diagnostic, Label, Place, Severity, Span};
use atria_framework::RUNTIME_KEY;
use atria_ipc::CompiledSize;
use i_slint_compiler::diagnostics::{BuildDiagnostics, ByteFormat, SourceFile, Spanned};
use i_slint_compiler::parser::{self, SyntaxKind, syntax_nodes};
use i_slint_compiler::project_file::{Overrides, ProjectFileData, SlintEdition};
use i_slint_compiler::source_path::SourcePath;
use slint_interpreter::{CompilationResult, Compiler, ComponentDefinition, DiagnosticLevel};

use crate::library::{self, Library, PREFIX, ROOT, RUNTIME_FILE, RUNTIME_GLOBALS};
use crate::services::lists;

/// The config's entry point.
pub(crate) const ENTRY: &str = "shell.slint";

/// The generated root's name, in the config's directory: no file has it.
const ROOT_FILE: &str = "__atria_root.slint";

/// A compiled config.
pub(crate) struct Compiled {
    /// The components the compile exports: the config's windows.
    pub(crate) windows: Vec<ComponentDefinition>,
    /// The compiler's warnings and the re-export conflicts; the compiler's infos are dropped.
    pub(crate) warnings: Vec<Diagnostic>,
    /// How long compiling took.
    pub(crate) elapsed: Duration,
    /// What was compiled.
    pub(crate) size: CompiledSize,
}

/// Where the bytes `start..end` of `file` are. Columns count characters, found from the start of
/// their line only: the view makes a place for every binding. The end leaves out trailing space,
/// which the compiler's span of an element name has.
pub(crate) fn place_in(file: &SourceFile, start: usize, end: usize) -> Place {
    let end = file
        .source()
        .and_then(|source| source.get(start..end))
        .map(str::trim_end)
        .filter(|covered| !covered.is_empty())
        .map_or(end, |covered| start + covered.len());
    let (line, column) = char_position(file, start);
    let (end_line, end_column) = char_position(file, end);
    Place {
        start,
        end,
        line,
        column,
        end_line,
        end_column,
    }
}

fn char_position(file: &SourceFile, offset: usize) -> (usize, usize) {
    let (line, byte_column) = file.line_column(offset, ByteFormat::Utf8);
    let line_start = offset.saturating_sub(byte_column.saturating_sub(1));
    let characters = file
        .source()
        .and_then(|source| source.get(line_start..offset))
        .map(|before| before.chars().count() + 1);
    (line, characters.unwrap_or(byte_column))
}

/// Where `at` is in its file; `None` for a source without one and for an invalid span.
pub(crate) fn place(at: &impl Spanned) -> Option<Place> {
    let file = at.source_file()?;
    let span = at.span();
    if !span.is_valid() {
        return None;
    }
    Some(place_in(
        file,
        span.offset,
        span.offset.saturating_add(span.length),
    ))
}

/// Where `diagnostic` is. The generated root has no text of its own: a finding on it is about
/// the config's `shell.slint`, whole.
fn span_of(diagnostic: &slint_interpreter::Diagnostic, dir: &Path) -> Option<Span> {
    let path = diagnostic.source_file()?;
    if path == dir.join(ROOT_FILE) {
        return Some(Span {
            path: dir.join(ENTRY),
            place: None,
        });
    }
    Some(Span {
        path: path.to_owned(),
        place: place(diagnostic),
    })
}

fn from_slint(diagnostic: &slint_interpreter::Diagnostic, dir: &Path) -> Diagnostic {
    let message = diagnostic.message();
    let found = if diagnostic.level() == DiagnosticLevel::Error {
        Diagnostic::error(message)
    } else {
        Diagnostic::warning(message)
    };
    let found = match span_of(diagnostic, dir) {
        Some(span) => found.at(span),
        None => found,
    };
    // Slint says only that a name can't be overridden; a window's own properties (`icon`,
    // `title`, `background`, ...) are the usual cause
    if message.starts_with("Cannot override property ") {
        return found
            .note(
                "the base already has a property of that name, such as a window's `icon` or \
                 `title`",
            )
            .help("rename the property");
    }
    let library_file = message
        .strip_prefix("Error reading requested import \"/@atria/")
        .and_then(|rest| rest.split_once('"'));
    if let Some((file, _)) = library_file {
        return found
            .note(format!("this binary's library has no `@atria/{file}`"))
            .help("check the config with the shell that registers its service, or fix the name");
    }
    match trap_section(diagnostic) {
        Some(section) => found.help(format!("see {TRAPS_GUIDE}#{section}")),
        None => found,
    }
}

/// The versioned page that explains the Slint traps of a shell.
const TRAPS_GUIDE: &str = concat!(
    "https://github.com/cyl3x/atria/blob/v",
    env!("CARGO_PKG_VERSION"),
    "/docs/guide/slint-for-shells.md"
);

/// Slint's message part and the section of [`TRAPS_GUIDE`] that explains it.
const TRAPS: [(&str, &str); 6] = [
    ("Cannot access id ", "limits-of-for-and-if"),
    ("is part of a binding loop", "measuring-and-binding-loops"),
    (
        "A global component cannot have animations",
        "a-global-cannot-animate",
    ),
    (
        "The property is not changed as part of this transition",
        "animations-inside-states",
    ),
    (
        "Cannot convert string to AccessibleRole",
        "accessible-role-text",
    ),
    // a syntax error of any kind says this; it is the trap when the line has `: if`
    ("Syntax error: expected '{'", "limits-of-for-and-if"),
];

fn trap_section(diagnostic: &slint_interpreter::Diagnostic) -> Option<&'static str> {
    let message = diagnostic.message();
    let (part, section) = TRAPS.iter().find(|(part, _)| message.contains(part))?;
    if part.starts_with("Syntax error")
        && !line_of(diagnostic).is_some_and(|line| line.contains(": if "))
    {
        return None;
    }
    Some(section)
}

fn line_of(diagnostic: &slint_interpreter::Diagnostic) -> Option<String> {
    let text = std::fs::read_to_string(diagnostic.source_file()?).ok()?;
    let (line, _) = diagnostic.line_column();
    text.lines().nth(line.checked_sub(1)?).map(str::to_owned)
}

/// Compiles the config in `dir` against `library`.
///
/// # Errors
///
/// The compiler's errors, with file, line and column, when the config doesn't compile or
/// `shell.slint` is missing; one without a place when its `Settings` global has the reserved
/// `atria` property.
pub(crate) fn compile(dir: &Path, library: &Rc<Library>) -> Result<Compiled, Vec<Diagnostic>> {
    compile_exports(dir, library, &all_exports())
}

/// The errors of the components the config's files export that no window instantiates: the
/// compiler checks one only as far as its imports go until something exports it, so `atria check`
/// compiles the config once more with each of them as an export. Empty when there are none.
pub(crate) fn unreached(dir: &Path, library: &Rc<Library>) -> Vec<Diagnostic> {
    let statements = exports::unreached(dir);
    if statements.is_empty() {
        return Vec::new();
    }
    compile_exports(dir, library, &statements)
        .err()
        .unwrap_or_default()
}

/// [`compile`] with the export statements `exports` in place of `export * from "shell.slint"`:
/// only the components they name are compiled, and only the files those import are read.
///
/// # Errors
///
/// As [`compile`].
pub(crate) fn compile_exports(
    dir: &Path,
    library: &Rc<Library>,
    exports: &str,
) -> Result<Compiled, Vec<Diagnostic>> {
    let entry = dir.join(ENTRY);
    if !entry.is_file() {
        return Err(vec![
            Diagnostic::error(format!("`{ENTRY}` is missing"))
                .at(Span {
                    path: entry,
                    place: None,
                })
                .note(format!("the config directory is {}", dir.display()))
                .help(format!(
                    "pass the directory that holds `{ENTRY}` to `--config`"
                )),
        ]);
    }
    let imports = library_imports(dir, library);
    let reexports = exports::reexports(dir);
    let started = Instant::now();
    let result = spin_on::spin_on(compiler(library, &imports).build_from_source(
        root_source(
            library,
            &format!("{exports}{}", reexports.statements),
            &imports,
        ),
        dir.join(ROOT_FILE),
    ));
    let elapsed = started.elapsed();
    tracing::info!(config = %dir.display(), elapsed_ms = elapsed.as_millis(), "config compiled");
    collect(&result, dir).map(|mut compiled| {
        compiled.warnings.extend(reexports.conflicts);
        compiled.elapsed = elapsed;
        compiled
    })
}

/// The names the config's `.slint` files in `dir` import or re-export from `@atria/<file>`; a
/// file that can't be read counts as importing nothing (compiling reports it).
pub(crate) fn library_imports(dir: &Path, library: &Library) -> BTreeSet<String> {
    let mut imports = BTreeSet::new();
    for path in slint_files(dir) {
        if let Ok(source) = std::fs::read_to_string(&path) {
            imports.extend(imports_of(source, &path, library));
        }
    }
    imports
}

/// Compiles `source` as a config's `shell.slint`, in a directory of its own.
///
/// # Errors
///
/// As [`compile`], and when the directory can't be made.
#[cfg(test)]
pub(crate) fn compile_source(
    source: &str,
    library: &Rc<Library>,
) -> Result<Compiled, Vec<Diagnostic>> {
    let directory =
        tempfile::tempdir().map_err(|source| vec![Diagnostic::error(source.to_string())])?;
    let entry = directory.path().join(ENTRY);
    std::fs::write(&entry, source).map_err(|source| vec![Diagnostic::error(source.to_string())])?;
    compile(directory.path(), library)
}

/// The names `source` (the file at `path`) imports or re-exports from `@atria/<file>`;
/// `export * from "@atria/<file>"` counts as every name the file exports. Read with Slint's own
/// parser, so comments and strings don't count.
fn imports_of(source: String, path: &Path, library: &Library) -> Vec<String> {
    let mut diagnostics = BuildDiagnostics::default();
    let document: syntax_nodes::Document =
        parser::parse(source, Some(SourcePath::new(path)), &mut diagnostics).into();
    let library_file = |node: &parser::SyntaxNode| {
        let module = node.child_token(SyntaxKind::StringLiteral)?;
        Some(
            module
                .text()
                .trim_matches('"')
                .strip_prefix(PREFIX)?
                .to_owned(),
        )
    };
    let from_library = |node: &parser::SyntaxNode| library_file(node).is_some();
    let imported = document
        .ImportSpecifier()
        .filter(|import| from_library(import))
        .filter_map(|import| import.ImportIdentifierList())
        .flat_map(|list| list.ImportIdentifier())
        .filter_map(|identifier| parser::identifier_text(&identifier.ExternalName()))
        .map(|name| name.to_string());
    let reexported = document
        .ExportsList()
        .filter(|exports| {
            exports
                .ExportModule()
                .is_some_and(|module| from_library(&module))
        })
        .flat_map(|exports| {
            let module = exports.ExportModule();
            let star = module
                .as_ref()
                .is_some_and(|module| module.child_token(SyntaxKind::Star).is_some());
            if star {
                let lists = lists::source(&[]);
                let source = module
                    .as_ref()
                    .and_then(|module| library_file(module))
                    .and_then(|file| library.source(&file, &lists).map(str::to_owned))
                    .unwrap_or_default();
                return exported_by(source, path);
            }
            exports
                .ExportSpecifier()
                .filter_map(|specifier| parser::identifier_text(&specifier.ExportIdentifier()))
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        });
    imported.chain(reexported).collect()
}

/// Every name a library file's `source` exports: what it declares (a service's file) and what it
/// re-exports by name (`lib.slint`).
fn exported_by(source: String, path: &Path) -> Vec<String> {
    let mut names: Vec<String> = library::exported_names(&source)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let document: syntax_nodes::Document = parser::parse(
        source,
        Some(SourcePath::new(path)),
        &mut BuildDiagnostics::default(),
    )
    .into();
    names.extend(
        document
            .ExportsList()
            .flat_map(|exports| exports.ExportSpecifier())
            .filter_map(|specifier| {
                let name = specifier.ExportName().map_or_else(
                    || parser::identifier_text(&specifier.ExportIdentifier()),
                    |alias| parser::identifier_text(&alias),
                )?;
                Some(name.to_string())
            }),
    );
    names
}

/// `export * from "shell.slint"`: the whole config.
fn all_exports() -> String {
    format!("export * from \"{ENTRY}\";\n")
}

/// The generated root: `exports`, the runtime's globals, and every service global whose file
/// `imports` names something of.
fn root_source(library: &Library, exports: &str, imports: &BTreeSet<String>) -> String {
    let mut source = exports.to_owned();
    let _infallible = writeln!(
        source,
        "export {{ {} }} from \"{PREFIX}{RUNTIME_FILE}\";",
        RUNTIME_GLOBALS.join(", ")
    );
    for global in library.imported(imports) {
        if let Some(file) = library.file_of(global) {
            let _infallible = writeln!(source, "export {{ {global} }} from \"{PREFIX}{file}\";");
        }
    }
    if imports.contains(lists::GLOBAL) {
        let _infallible = writeln!(
            source,
            "export {{ {} }} from \"{PREFIX}{}\";",
            lists::GLOBAL,
            lists::FILE
        );
    }
    source
}

/// What every compile of a config sets: where `@atria` is, and the edition, without which the
/// compiler warns on every config.
fn overrides() -> Overrides {
    Overrides {
        project: ProjectFileData {
            library_paths: Some(HashMap::from([("atria".to_owned(), PathBuf::from(ROOT))])),
            edition: Some(SlintEdition::V1_19),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A compiler that serves `library`; `Lists` gets the callbacks of the row types of the files
/// `imports` names something of, and none when the config doesn't import it.
fn compiler(library: &Rc<Library>, imports: &BTreeSet<String>) -> Compiler {
    let files: Vec<(&str, &str)> = library.files().collect();
    let lists = if imports.contains(lists::GLOBAL) {
        let reachable: Vec<(&str, &str)> = files
            .iter()
            .copied()
            .filter(|(path, source)| {
                *path != library::ENTRY
                    && library::exported_names(source)
                        .iter()
                        .any(|name| imports.contains(*name))
            })
            .collect();
        lists::source(&reachable)
    } else {
        lists::source(&[])
    };
    let known: Vec<String> = files
        .iter()
        .map(|(path, _)| (*path).to_owned())
        .chain([lists::FILE.to_owned()])
        .collect();
    let library = Rc::clone(library);
    let mut compiler = Compiler::default();
    compiler.set_overrides(overrides(), i_slint_core::InternalToken);
    compiler.set_file_loader(move |path| {
        let source = path
            .strip_prefix(ROOT)
            .ok()
            .and_then(|path| path.to_str())
            .and_then(|path| library.source(path, &lists))
            .map(|source| Ok(absolute_imports(source, &known)));
        Box::pin(std::future::ready(source))
    });
    compiler
}

/// The library's source with its relative imports made absolute. The compiler falls back to the
/// work directory for a relative import it can't find on disk, so a config's file named like a
/// library file would be loaded in place of the library's own.
fn absolute_imports(source: &str, files: &[String]) -> String {
    const FROM: &str = "from \"";
    // one pass over the source: a replace per library file would scan and copy it once for each
    let mut absolute = String::with_capacity(source.len() + FROM.len());
    let mut rest = source;
    while let Some((before, after)) = rest.split_once(FROM) {
        absolute.push_str(before);
        absolute.push_str(FROM);
        let Some((path, tail)) = after.split_once('"') else {
            rest = after;
            break;
        };
        if files.iter().any(|file| file == path) {
            absolute.push_str(ROOT);
            absolute.push('/');
        }
        absolute.push_str(path);
        absolute.push('"');
        rest = tail;
    }
    absolute.push_str(rest);
    absolute
}

fn collect(result: &CompilationResult, dir: &Path) -> Result<Compiled, Vec<Diagnostic>> {
    let mut found: Vec<Diagnostic> = Vec::new();
    let mut noted = false;
    for diagnostic in result.diagnostics() {
        match diagnostic.level() {
            DiagnosticLevel::Error | DiagnosticLevel::Warning => {
                found.push(from_slint(&diagnostic, dir));
                noted = true;
            }
            // an info is a suggestion, not a problem of the config; its notes go with it
            DiagnosticLevel::Info => noted = false,
            // a note explains the error or warning before it
            DiagnosticLevel::Note => {
                if let Some(last) = found.last_mut().filter(|_| noted) {
                    match span_of(&diagnostic, dir).filter(|span| span.place.is_some()) {
                        Some(span) => last.labels.push(Label {
                            span,
                            text: diagnostic.message().to_owned(),
                        }),
                        None => last.notes.push(diagnostic.message().to_owned()),
                    }
                }
            }
            _ => {}
        }
    }
    let (errors, warnings): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|found| found.severity == Severity::Error);
    if !errors.is_empty() {
        return Err(errors);
    }
    let windows: Vec<ComponentDefinition> = result.components().collect();
    if let Some(window) = windows.first()
        && window
            .global_properties_and_callbacks("Settings")
            .is_some_and(|mut properties| properties.any(|(name, _)| name == RUNTIME_KEY))
    {
        return Err(vec![
            Diagnostic::error(format!(
                "`Settings` has the reserved property `{RUNTIME_KEY}`"
            ))
            .note(format!(
                "settings.toml's `[{RUNTIME_KEY}]` table is the runtime's"
            ))
            .help("rename the property"),
        ]);
    }
    Ok(Compiled {
        windows,
        warnings,
        elapsed: Duration::ZERO,
        size: result
            .compilation_unit(i_slint_core::InternalToken)
            .map(size_of)
            .unwrap_or_default(),
    })
}

/// What the lowered item tree holds, counted by summing the lengths of its lists: microseconds,
/// not a walk of the expressions.
fn size_of(unit: &i_slint_compiler::llr::CompilationUnit) -> CompiledSize {
    let count = |length: usize| u64::try_from(length).unwrap_or(u64::MAX);
    let mut size = CompiledSize {
        components: count(unit.sub_components.len()),
        globals: count(unit.globals.len()),
        ..CompiledSize::default()
    };
    for component in &unit.sub_components {
        size.items = size.items.saturating_add(count(component.items.len()));
        size.properties = size
            .properties
            .saturating_add(count(component.properties.len()));
        size.bindings = size
            .bindings
            .saturating_add(count(component.property_init.len()));
        size.repeaters = size
            .repeaters
            .saturating_add(count(component.repeated.len()));
    }
    for global in &unit.globals {
        size.properties = size
            .properties
            .saturating_add(count(global.properties.len()));
        size.bindings = size
            .bindings
            .saturating_add(count(global.init_values.len()));
    }
    size
}

/// The sum of two compiles' sizes.
pub(crate) fn add_sizes(a: CompiledSize, b: CompiledSize) -> CompiledSize {
    CompiledSize {
        components: a.components.saturating_add(b.components),
        items: a.items.saturating_add(b.items),
        properties: a.properties.saturating_add(b.properties),
        bindings: a.bindings.saturating_add(b.bindings),
        repeaters: a.repeaters.saturating_add(b.repeaters),
        globals: a.globals.saturating_add(b.globals),
    }
}

/// How a config's windows divide at startup: what the first frame needs compiles first, what
/// only waits to be shown after it. Each field is the export statements of a compile
/// ([`compile_exports`]).
#[derive(Debug)]
pub(crate) struct Startup {
    /// The windows that show at once, and what isn't a window.
    pub(crate) first: String,
    /// The windows that start hidden, and what isn't a window.
    pub(crate) deferred: String,
}

/// What `shell.slint` exports, by what startup needs of it.
enum Role {
    /// A window that shows when the shell starts.
    Window,
    /// A window that exists hidden until something shows it.
    Deferred,
    /// A global, a struct or an enum.
    Other,
    /// A name this can't find declared in its file: re-exported further, or renamed.
    Unknown,
}

/// Divides the exports of `dir`'s `shell.slint` for a two-step startup. `None` when no window
/// shows at once or none is deferred, when `shell.slint` is anything but re-exports of the form
/// `export { Name } from "file.slint";`, or when a name is declared somewhere this doesn't look.
/// A window is deferred when its component sets `starts-hidden: true` itself, binds `shown-while`,
/// or inherits `Logic`, and doesn't set `lock`.
pub(crate) fn startup_split(dir: &Path) -> Option<Startup> {
    let document = parse_file(&dir.join(ENTRY))?;
    let (mut first, mut deferred) = (String::new(), String::new());
    let (mut windows, mut waiting) = (0_usize, 0_usize);
    for node in document.children() {
        if node.kind() != SyntaxKind::ExportsList {
            return None;
        }
        let exports = syntax_nodes::ExportsList::from(node);
        // `export * from` names nothing to divide
        exports.ExportSpecifier().next()?;
        let module = exports.ExportModule()?;
        let file = module.child_token(SyntaxKind::StringLiteral)?;
        let file = file.text().trim_matches('"');
        let (mut first_names, mut deferred_names) = (Vec::new(), Vec::new());
        for specifier in exports.ExportSpecifier() {
            let name = parser::identifier_text(&specifier.ExportIdentifier())?;
            let exported = match specifier.ExportName() {
                Some(alias) => format!("{name} as {}", parser::identifier_text(&alias)?),
                None => name.to_string(),
            };
            match role(&dir.join(file), &name) {
                Role::Window => {
                    windows += 1;
                    first_names.push(exported);
                }
                Role::Deferred => {
                    waiting += 1;
                    deferred_names.push(exported);
                }
                Role::Other => {
                    first_names.push(exported.clone());
                    deferred_names.push(exported);
                }
                // in both halves it would be created twice
                Role::Unknown => return None,
            }
        }
        for (names, statements) in [(first_names, &mut first), (deferred_names, &mut deferred)] {
            if !names.is_empty() {
                statements.extend(["export { ", &names.join(", "), " } from \"", file, "\";\n"]);
            }
        }
    }
    (windows > 0 && waiting > 0).then_some(Startup { first, deferred })
}

fn role(path: &Path, name: &str) -> Role {
    let Some(document) = parse_file(path) else {
        return Role::Unknown;
    };
    let named = |identifier: Option<syntax_nodes::DeclaredIdentifier>| {
        identifier
            .and_then(|identifier| parser::identifier_text(&identifier))
            .is_some_and(|declared| declared == name)
    };
    let exported = || document.ExportsList();
    let is_type = document
        .StructDeclaration()
        .chain(exported().flat_map(|exports| exports.StructDeclaration()))
        .any(|item| named(Some(item.DeclaredIdentifier())))
        || document
            .EnumDeclaration()
            .chain(exported().flat_map(|exports| exports.EnumDeclaration()))
            .any(|item| named(Some(item.DeclaredIdentifier())));
    if is_type {
        return Role::Other;
    }
    let Some(component) = document
        .Component()
        .chain(exported().filter_map(|exports| exports.Component()))
        .find(|component| named(Some(component.DeclaredIdentifier())))
    else {
        return Role::Unknown;
    };
    let keyword = component.child_token(SyntaxKind::Identifier);
    if keyword.is_some_and(|keyword| matches!(keyword.text(), "global" | "interface")) {
        return Role::Other;
    }
    let (mut hidden, mut lock, mut shown_while) = (false, false, false);
    for binding in component.Element().Binding() {
        let Some(property) = binding.child_token(SyntaxKind::Identifier) else {
            continue;
        };
        let value: String = binding
            .BindingExpression()
            .text()
            .to_string()
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ';')
            .collect();
        match property.text().replace('_', "-").as_str() {
            "starts-hidden" => hidden = value == "true",
            "lock" => lock = true,
            "shown-while" => shown_while = true,
            _ => {}
        }
    }
    // a `Logic` has nothing to draw, so nothing waits for it before the first frame
    let logic = component
        .Element()
        .QualifiedName()
        .is_some_and(|base| base.text().to_string().trim() == "Logic");
    if (hidden || logic || shown_while) && !lock {
        Role::Deferred
    } else {
        Role::Window
    }
}

/// The parse tree of `path`, or `None` when it can't be read. Syntax errors stay in the tree: the
/// compiler reports them.
fn parse_file(path: &Path) -> Option<syntax_nodes::Document> {
    let source = std::fs::read_to_string(path).ok()?;
    Some(
        parser::parse(
            source,
            Some(SourcePath::new(path)),
            &mut BuildDiagnostics::default(),
        )
        .into(),
    )
}

/// A config's object tree as the compiler first resolves it, before any lowering: its elements,
/// bindings and expressions as the source wrote them. The interpreter keeps none of it, so
/// [`resolved`] compiles the config once more; only `atria check`'s lints do.
pub(crate) struct Resolved {
    loader: i_slint_compiler::typeloader::TypeLoader,
    /// The compiled tree stays alive with the raw one: some references of the raw tree point
    /// into elements it owns, and one that outlives its element panics when read.
    _lowered: i_slint_compiler::typeloader::TypeLoader,
    path: SourcePath,
}

impl Resolved {
    /// The generated root, which exports the config's windows and the globals it uses.
    pub(crate) fn root(&self) -> Option<&i_slint_compiler::object_tree::Document> {
        self.loader.get_document(&self.path)
    }

    /// The path of the generated root, which no file has.
    pub(crate) fn root_path(&self) -> &SourcePath {
        &self.path
    }
}

/// Whether `path` is one of the config's own files: not under the library's directory, and not
/// a built-in file (`std-widgets.slint`'s), which has no path on disk.
pub(crate) fn is_config_file(path: &SourcePath) -> bool {
    path.as_native_path()
        .is_some_and(|path| !path.starts_with(ROOT))
}

/// The object tree of the config in `dir`, or `None` when it doesn't compile.
pub(crate) fn resolved(dir: &Path, library: &Rc<Library>) -> Option<Resolved> {
    let imports = library_imports(dir, library);
    let reexports = exports::reexports(dir);
    let mut compiler = compiler(library, &imports);
    let mut configuration = compiler
        .compiler_configuration(i_slint_core::InternalToken)
        .clone();
    overrides().apply(None, &mut configuration);
    configuration.inline_all_elements = false;
    let root = SourcePath::new(dir.join(ROOT_FILE));
    let source = root_source(
        library,
        &format!("{}{}", all_exports(), reexports.statements),
        &imports,
    );
    let (diagnostics, lowered, raw) =
        spin_on::spin_on(i_slint_compiler::load_root_file_with_raw_type_loader(
            &root,
            source,
            BuildDiagnostics::default(),
            configuration,
        ));
    if diagnostics.has_errors() {
        return None;
    }
    raw.map(|loader| Resolved {
        loader,
        _lowered: lowered,
        path: root,
    })
}

/// The `.slint` files under `dir`, hidden directories left out. A linked directory is followed
/// once: a link back up the tree isn't read again.
fn slint_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_owned()];
    let mut visited = BTreeSet::new();
    while let Some(dir) = pending.pop() {
        if !visited.insert(dir.canonicalize().unwrap_or_else(|_| dir.clone())) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            if path.is_dir() && !hidden {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "slint")
            {
                files.push(path);
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_import_is_read_with_slints_parser() {
        let source = r#"
            // import { Fake } from "@atria/fake.slint";
            import { LayerWindow } from "@atria/lib.slint";
            import { SampleHold as Hold, Sample } from "@atria/sample.slint";
            import { Local } from "local.slint";
            export { Levels } from "@atria/levels.slint";
        "#;
        let mut names = imports_of(
            source.to_owned(),
            Path::new("shell.slint"),
            &Library::new([]),
        );
        names.sort();
        assert_eq!(names, ["LayerWindow", "Levels", "Sample", "SampleHold"]);
    }

    #[test]
    fn a_library_file_imports_the_library_by_absolute_path() {
        let files = ["window.slint".to_owned()];
        assert_eq!(
            absolute_imports(
                "import { A } from \"window.slint\";\nimport { B } from \"mine.slint\";",
                &files
            ),
            "import { A } from \"/@atria/window.slint\";\nimport { B } from \"mine.slint\";"
        );
    }

    #[test]
    fn a_missing_entry_is_an_error_with_its_path() {
        let directory = tempfile::tempdir().unwrap();
        let errors = compile(directory.path(), &Rc::new(Library::new([])))
            .err()
            .unwrap();
        assert!(
            errors[0].short(Path::new("")).contains("shell.slint"),
            "{errors:?}"
        );
    }

    fn library() -> Rc<Library> {
        Rc::new(Library::new([]))
    }

    /// A config of `files` in a directory of its own, removed when it drops.
    fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, source) in files {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, source).unwrap();
        }
        dir
    }

    fn window_names(compiled: &Compiled) -> Vec<String> {
        let mut names: Vec<_> = compiled
            .windows
            .iter()
            .map(|window| window.name().to_owned())
            .collect();
        names.sort();
        names
    }

    fn globals_of(compiled: &Compiled) -> Vec<String> {
        compiled
            .windows
            .first()
            .map(|window| window.globals().collect())
            .unwrap_or_default()
    }

    const WINDOW: &str = "import { LayerWindow } from \"@atria/lib.slint\";\n";

    const BAR_WITH_TICKER: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        export global Ticker { in property <int> count; }
        export component Bar inherits LayerWindow { per-output: true; }
    "#;

    /// A config whose bar shows at once and whose panel and osd start hidden.
    fn startup() -> tempfile::TempDir {
        fixture(&[
            (
                "shell.slint",
                "export { Bar, State } from \"bar.slint\";\nexport { Panel, Osd } from \"panel.slint\";\n",
            ),
            (
                "bar.slint",
                &format!(
                    "{WINDOW}export global State {{ in-out property <bool> open; }}\n\
                     export component Bar inherits LayerWindow {{ per-output: true; }}\n"
                ),
            ),
            (
                "panel.slint",
                &format!(
                    "{WINDOW}export component Panel inherits LayerWindow {{\n    starts-hidden: true;\n    \
                     for i in 3: Text {{ text: i; }}\n}}\n\
                     export component Osd inherits LayerWindow {{ starts-hidden: true; }}\n"
                ),
            ),
        ])
    }

    #[test]
    fn a_link_back_up_the_tree_is_followed_once_and_a_linked_directory_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("config");
        let linked = dir.path().join("elsewhere");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::write(root.join("shell.slint"), "").unwrap();
        std::fs::write(linked.join("lib.slint"), "").unwrap();
        std::os::unix::fs::symlink(&root, root.join("sub/loop")).unwrap();
        std::os::unix::fs::symlink(&linked, root.join("linked")).unwrap();
        let mut found: Vec<_> = slint_files(&root)
            .iter()
            .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
            .collect();
        found.sort();
        assert_eq!(found, ["lib.slint", "shell.slint"]);
    }

    #[test]
    fn the_compiled_size_counts_what_the_config_declares() {
        let small = compile_source(
            &format!("{WINDOW}export component A inherits LayerWindow {{}}\n"),
            &library(),
        )
        .unwrap();
        let larger = compile_source(
            &format!(
                "{WINDOW}export component A inherits LayerWindow {{\n    in property <[string]> names;\n    \
                 for name in names: Text {{ text: name; }}\n    Text {{ text: \"one\"; }}\n    \
                 Text {{ text: \"two\"; }}\n}}\n"
            ),
            &library(),
        )
        .unwrap();
        assert!(
            small.size.components > 0 && small.size.globals > 0,
            "{:?}",
            small.size
        );
        assert!(larger.size.items > small.size.items);
        assert!(larger.size.components > small.size.components);
        assert!(larger.size.repeaters > small.size.repeaters);
        assert!(larger.size.bindings > small.size.bindings);
        assert!(larger.size.properties > small.size.properties);
    }

    #[test]
    fn a_settings_property_named_atria_is_an_error_naming_the_reserved_key() {
        let source = format!(
            "{WINDOW}export global Settings {{ in property <string> atria; }}\nexport component Bar inherits LayerWindow {{}}\n"
        );
        let errors = compile_source(&source, &library()).err().unwrap();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("`atria`"), "{errors:?}");
        assert!(errors[0].message.contains("reserved"), "{errors:?}");
        crate::check::assert_worded(&errors[0]);
        let fine = format!(
            "{WINDOW}export global Settings {{ in property <string> lock; }}\nexport component Bar inherits LayerWindow {{}}\n"
        );
        assert!(compile_source(&fine, &library()).is_ok());
    }

    #[test]
    fn errors_carry_their_line_and_column() {
        let errors = compile_source(
            &format!(
                "{WINDOW}export component Bar inherits LayerWindow {{\n    colour: red;\n}}\n"
            ),
            &library(),
        )
        .err()
        .unwrap();
        let error = &errors[0];
        assert!(error.short(Path::new("")).contains(":3:5: "), "{error:?}");
    }

    #[test]
    fn a_property_named_like_the_windows_own_says_so() {
        let errors = compile_source(
            &format!(
                "{WINDOW}export component Bar inherits LayerWindow {{\n    in property <string> icon;\n}}\n"
            ),
            &library(),
        )
        .err()
        .unwrap();
        assert!(errors[0].message.contains("'icon'"), "{errors:?}");
        assert!(
            errors[0].notes[0].contains("a window's `icon`"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_star_reexport_of_a_library_file_imports_its_names() {
        let names = imports_of(
            "export * from \"@atria/lib.slint\";".to_owned(),
            Path::new("all.slint"),
            &Library::new([]),
        );
        assert!(names.iter().any(|name| name == "LayerWindow"), "{names:?}");
        assert!(names.iter().any(|name| name == "Lists"), "{names:?}");
    }

    #[test]
    fn the_first_compile_has_the_windows_that_show_at_once_and_the_second_the_rest() {
        let dir = startup();
        let dir = dir.path();
        let split = startup_split(dir).expect("a config with hidden windows splits");
        let first = compile_exports(dir, &library(), &split.first).unwrap();
        let deferred = compile_exports(dir, &library(), &split.deferred).unwrap();
        assert_eq!(window_names(&first), ["Bar"]);
        assert_eq!(window_names(&deferred), ["Osd", "Panel"]);
        assert!(
            first.size.components < compile(dir, &library()).unwrap().size.components,
            "the first compile leaves the panel's components out"
        );
        // what isn't a window goes to both
        assert!(split.first.contains("State") && split.deferred.contains("State"));
    }

    #[test]
    fn a_window_that_binds_shown_while_waits_for_the_first_frame() {
        let dir = fixture(&[
            (
                "shell.slint",
                "export { Bar } from \"bar.slint\";\nexport { Dialog, Plain } from \"w.slint\";\n",
            ),
            (
                "bar.slint",
                &format!(
                    "{WINDOW}export component Bar inherits LayerWindow {{ per-output: true; }}\n"
                ),
            ),
            (
                "w.slint",
                &format!(
                    "{WINDOW}component Base inherits LayerWindow {{ starts-hidden: true; }}\n\
                     export component Dialog inherits Base {{ shown-while: Flag.on; }}\n\
                     export component Plain inherits Base {{ }}\n\
                     export global Flag {{ in-out property <bool> on; }}\n"
                ),
            ),
        ]);
        let split = startup_split(dir.path()).expect("Dialog waits");
        assert!(split.first.contains("Bar") && split.first.contains("Plain"));
        assert!(split.deferred.contains("Dialog") && !split.deferred.contains("Plain"));
        let always = fixture(&[
            ("shell.slint", "export { Bar, Dialog } from \"w.slint\";\n"),
            (
                "w.slint",
                &format!(
                    "{WINDOW}export component Bar inherits LayerWindow {{ }}\n\
                     export component Dialog inherits LayerWindow {{ shown_while: true; }}\n"
                ),
            ),
        ]);
        assert_eq!(
            startup_split(always.path()).map(|split| split.deferred),
            Some("export { Dialog } from \"w.slint\";\n".to_owned()),
            "binding it alone defers a window, and `_` is a `-`"
        );
    }

    #[test]
    fn nothing_is_deferred_that_might_show_at_startup() {
        let window =
            |body: &str| format!("{WINDOW}export component W inherits LayerWindow {{ {body} }}\n");
        let bar = window("per-output: true;").replace("W inherits", "Bar inherits");
        for (body, deferred) in [
            ("starts-hidden: true;", true),
            ("starts-hidden : true;", true),
            ("starts-hidden: false;", false),
            ("starts-hidden: Settings.hidden;", false),
            ("starts-hidden: true; lock: true;", false),
            ("", false),
        ] {
            let dir = fixture(&[
                (
                    "shell.slint",
                    "export { Bar } from \"bar.slint\";\nexport { W } from \"w.slint\";\n",
                ),
                ("bar.slint", &bar),
                ("w.slint", &window(body)),
            ]);
            assert_eq!(startup_split(dir.path()).is_some(), deferred, "{body}");
        }
    }

    #[test]
    fn a_name_declared_elsewhere_or_a_star_reexport_keeps_the_config_in_one_compile() {
        let hidden = format!(
            "{WINDOW}export component Panel inherits LayerWindow {{ starts-hidden: true; }}\n"
        );
        let bar = format!("{WINDOW}export component Bar inherits LayerWindow {{ }}\n");
        let renamed = format!(
            "{WINDOW}component OsdImpl inherits LayerWindow {{ }}\nexport {{ OsdImpl as Osd }}\n"
        );
        for (shell, others) in [
            (
                "export { Bar } from \"bar.slint\";\nexport { Panel } from \"panel.slint\";\nexport { Osd } from \"widgets/index.slint\";\n",
                vec![
                    (
                        "widgets/index.slint",
                        "export { Osd } from \"osd.slint\";\n".to_owned(),
                    ),
                    ("widgets/osd.slint", bar.replace("Bar", "Osd")),
                ],
            ),
            (
                "export { Bar } from \"bar.slint\";\nexport { Panel } from \"panel.slint\";\nexport { Osd } from \"osd.slint\";\n",
                vec![("osd.slint", renamed.clone())],
            ),
            (
                "export { Bar } from \"bar.slint\";\nexport { Panel } from \"panel.slint\";\nexport * from \"osd.slint\";\n",
                vec![("osd.slint", bar.replace("Bar", "Osd"))],
            ),
        ] {
            let mut files = vec![
                ("shell.slint", shell.to_owned()),
                ("bar.slint", bar.clone()),
                ("panel.slint", hidden.clone()),
            ];
            files.extend(others);
            let files: Vec<(&str, &str)> = files
                .iter()
                .map(|(name, source)| (*name, source.as_str()))
                .collect();
            let dir = fixture(&files);
            assert!(startup_split(dir.path()).is_none(), "{shell}");
            // and the one compile has every window once
            let compiled =
                compile(dir.path(), &library()).unwrap_or_else(|e| panic!("{shell}: {e:?}"));
            assert_eq!(window_names(&compiled), ["Bar", "Osd", "Panel"], "{shell}");
        }
    }

    #[test]
    fn an_error_in_the_deferred_half_reports_its_file_and_line() {
        let dir = startup();
        let dir = dir.path();
        std::fs::write(
            dir.join("panel.slint"),
            format!("{WINDOW}export component Panel inherits LayerWindow {{\n    starts-hidden: true;\n    colour: red;\n}}\nexport component Osd inherits LayerWindow {{ starts-hidden: true; }}\n"),
        )
        .unwrap();
        let split = startup_split(dir).unwrap();
        assert!(compile_exports(dir, &library(), &split.first).is_ok());
        let Err(errors) = compile_exports(dir, &library(), &split.deferred) else {
            panic!("the broken panel compiled");
        };
        let first = errors.first().unwrap();
        let span = first.primary.as_ref().unwrap();
        assert!(span.path.ends_with("panel.slint"));
        assert_eq!(span.place.unwrap().line, 4);
    }

    #[test]
    fn a_global_declared_in_a_widgets_file_reaches_the_runtime() {
        let dir = fixture(&[
            ("shell.slint", "export { Bar } from \"bar.slint\";\n"),
            ("bar.slint", BAR_WITH_TICKER),
        ]);
        let compiled = compile(dir.path(), &library()).unwrap();
        assert!(globals_of(&compiled).contains(&"Ticker".to_owned()));
        assert!(compiled.warnings.is_empty(), "{:?}", compiled.warnings);
    }

    #[test]
    fn a_config_dir_with_a_leading_parent_keeps_its_global_reexports() {
        let dir = fixture(&[
            ("shell.slint", "export { Bar } from \"bar.slint\";\n"),
            ("bar.slint", BAR_WITH_TICKER),
        ]);
        // the fixture as `--config ../../…/tmp/…` names it from the work directory
        let up = std::env::current_dir().unwrap().components().count() - 1;
        let relative: PathBuf = std::iter::repeat_n(Path::new(".."), up)
            .collect::<PathBuf>()
            .join(dir.path().strip_prefix("/").unwrap());
        assert!(relative.starts_with(".."), "{}", relative.display());
        assert_eq!(
            exports::reexports(&relative).statements,
            "export { Ticker } from \"bar.slint\";\n"
        );
    }

    #[test]
    fn a_global_that_shell_slint_exports_is_not_exported_twice() {
        for shell in [
            "export { Bar, Ticker } from \"bar.slint\";\n",
            "export * from \"bar.slint\";\n",
            "import { Ticker } from \"bar.slint\";\nexport { Ticker as Ticker }\nexport { Bar } from \"bar.slint\";\n",
        ] {
            let dir = fixture(&[("shell.slint", shell), ("bar.slint", BAR_WITH_TICKER)]);
            assert_eq!(exports::reexports(dir.path()).statements, "", "{shell}");
            let compiled =
                compile(dir.path(), &library()).unwrap_or_else(|e| panic!("{shell}: {e:?}"));
            let tickers = globals_of(&compiled)
                .iter()
                .filter(|name| *name == "Ticker")
                .count();
            assert_eq!(tickers, 1, "{shell}");
        }
    }

    #[test]
    fn a_global_exported_through_an_alias_or_a_separate_export_is_found() {
        let dir = fixture(&[
            ("shell.slint", "export { Bar } from \"bar.slint\";\n"),
            (
                "bar.slint",
                &format!(
                    "{WINDOW}global Hidden {{ in property <int> n; }}\nexport {{ Hidden as Seen }}\nexport component Bar inherits LayerWindow {{}}\n"
                ),
            ),
        ]);
        assert_eq!(
            exports::reexports(dir.path()).statements,
            "export { Seen } from \"bar.slint\";\n"
        );
        let compiled = compile(dir.path(), &library()).unwrap();
        assert!(globals_of(&compiled).contains(&"Seen".to_owned()));
    }

    #[test]
    fn a_compile_error_spans_the_token_at_fault() {
        let source = "import { LayerWindow } from \"@atria/lib.slint\";\n\
                      export component Panel inherits LayerWindow { colour: red; }\n";
        let errors = compile_source(source, &library()).err().unwrap();
        let place = errors[0].primary.as_ref().unwrap().place.unwrap();
        assert_eq!(source.get(place.start..place.end), Some("colour"));
    }

    #[test]
    fn columns_count_characters_and_the_span_is_the_token() {
        let source = "import { LayerWindow } from \"@atria/lib.slint\";\n\
                      export component Panel inherits LayerWindow { // ä ö\n\
                      colour: red; }\n";
        let errors = compile_source(source, &library()).err().unwrap();
        let place = errors[0].primary.as_ref().unwrap().place.unwrap();
        assert_eq!(source.get(place.start..place.end), Some("colour"));
        assert_eq!((place.line, place.column), (3, 1));
        let source = "import { LayerWindow } from \"@atria/lib.slint\";\n\
                      export component Panel inherits LayerWindow { /* ä */ colour: red; }\n";
        let errors = compile_source(source, &library()).err().unwrap();
        let place = errors[0].primary.as_ref().unwrap().place.unwrap();
        assert_eq!(source.get(place.start..place.end), Some("colour"));
        // the head is 46 characters; "/* ä */ " is eight characters and nine bytes
        assert_eq!(place.column, 55);
        assert_eq!((place.end_line, place.end_column), (2, place.column + 6));
    }

    fn compile_in(source: &str) -> (tempfile::TempDir, Vec<Diagnostic>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(ENTRY), source).unwrap();
        let found = compile(dir.path(), &library()).err().unwrap();
        (dir, found)
    }

    const TRAP_CASES: [(&str, &str, &str, &str); 6] = [
        (
            "",
            "for x in [1, 2]: if x > 1: Text { }",
            "Syntax error",
            "limits-of-for-and-if",
        ),
        (
            "",
            "if true: t := Text { } Text { text: t.text; }",
            "Cannot access id",
            "limits-of-for-and-if",
        ),
        (
            "",
            "property <length> a: b; property <length> b: a; Text { x: a; }",
            "binding loop",
            "measuring-and-binding-loops",
        ),
        (
            "global G { in-out property <float> f; animate f { duration: 1s; } }",
            "Text { text: \"\\{G.f}\"; }",
            "cannot have animations",
            "a-global-cannot-animate",
        ),
        (
            "",
            "in property <bool> o; r := Rectangle { states [ s when o: { r.opacity: 1; in { animate r.background { duration: 1s; } } } ] }",
            "not changed as part of this transition",
            "animations-inside-states",
        ),
        (
            "component N inherits Rectangle { in property <string> text; accessible-role: text; }",
            "N { }",
            "Cannot convert string to AccessibleRole",
            "accessible-role-text",
        ),
    ];

    fn trap_source(prelude: &str, body: &str) -> String {
        format!(
            "import {{ LayerWindow }} from \"@atria/lib.slint\";\n\
             {prelude}\n\
             export component A inherits LayerWindow {{ namespace: \"a\"; {body} }}\n"
        )
    }

    #[test]
    fn a_known_slint_trap_links_its_guide_section() {
        for (prelude, body, message, section) in TRAP_CASES {
            let source = trap_source(prelude, body);
            let (_dir, found) = compile_in(&source);
            let linked: Vec<_> = found
                .iter()
                .filter(|error| error.message.contains(message))
                .collect();
            assert!(!linked.is_empty(), "{message}: {found:?}");
            let help = format!("see {TRAPS_GUIDE}#{section}");
            for error in linked {
                assert_eq!(error.help.as_deref(), Some(help.as_str()), "{error:?}");
                assert!(!help.ends_with('.'));
            }
        }
    }

    #[test]
    fn an_error_that_is_no_known_trap_has_no_guide_link() {
        let (_dir, found) = compile_in(&trap_source("", "Text { text: nothing; }"));
        assert_ne!(found.len(), 0);
        assert!(found.iter().all(|error| error.help.is_none()), "{found:?}");
        let (_dir, found) = compile_in(&trap_source("", "Text { text: \"a\" "));
        assert!(found.iter().all(|error| error.help.is_none()), "{found:?}");
    }

    #[test]
    #[ignore = "needs docs/guide"]
    fn the_trap_table_names_sections_of_the_guide() {
        let guide = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide/slint-for-shells.md"),
        )
        .unwrap();
        let headings: Vec<String> = guide
            .lines()
            .filter_map(|line| line.strip_prefix("### "))
            .map(|heading| {
                heading
                    .chars()
                    .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-'))
                    .collect::<String>()
                    .to_lowercase()
                    .replace(' ', "-")
            })
            .collect();
        for (_, section) in TRAPS {
            assert!(headings.iter().any(|h| h == section), "{section}");
        }
    }

    #[test]
    fn a_finding_on_the_generated_root_points_at_shell_slint_without_a_place() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(ENTRY), "export component Card { }\n").unwrap();
        let found = compile(dir.path(), &library()).unwrap().warnings;
        let [warning] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert!(warning.message.contains("Card"), "{warning:?}");
        assert_eq!(
            warning.primary,
            Some(Span {
                path: dir.path().join(ENTRY),
                place: None
            })
        );
    }

    #[test]
    fn a_missing_shell_slint_has_no_place_and_names_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let found = compile(dir.path(), &library()).err().unwrap();
        assert_eq!(
            found[0].notes,
            [format!("the config directory is {}", dir.path().display())]
        );
        crate::check::assert_worded(&found[0]);
        assert_eq!(
            found[0].primary,
            Some(Span {
                path: dir.path().join(ENTRY),
                place: None
            })
        );
    }

    #[test]
    fn slints_note_is_a_label_at_its_place() {
        let source = "import { LayerWindow } from \"@atria/lib.slint\";\n\
            export component Panel inherits LayerWindow {\n\
            Rectangle {\n\
            states [ a when true: { in { animate * { duration: 1s; } animate * { duration: 2s; } } } ]\n\
            }\n\
            }\n";
        let (_dir, found) = compile_in(source);
        let [error] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert!(error.message.contains("animate *"), "{error:?}");
        let [label] = error.labels.as_slice() else {
            panic!("{error:?}");
        };
        assert_eq!(label.text, "The first 'animate *' is here");
        assert!(label.span.place.is_some(), "{label:?}");
    }

    #[test]
    fn a_property_a_window_has_gets_the_help_to_rename_it() {
        let (_dir, found) = compile_in(
            "import { LayerWindow } from \"@atria/lib.slint\";\n\
             export component Panel inherits LayerWindow { in property <string> title; }\n",
        );
        let [error] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert!(
            error.message.starts_with("Cannot override property "),
            "{error:?}"
        );
        assert_eq!(error.help.as_deref(), Some("rename the property"));
        assert_eq!(
            error.notes,
            ["the base already has a property of that name, such as a window's `icon` or `title`"]
        );
    }

    #[test]
    fn an_import_the_library_lacks_says_which_library_file() {
        let (_dir, found) = compile_in(
            "import { Nope } from \"@atria/nope.slint\";\n\
             import { LayerWindow } from \"@atria/lib.slint\";\n\
             export component Panel inherits LayerWindow { }\n",
        );
        let [error] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert!(
            error
                .message
                .starts_with("Error reading requested import \"/@atria/nope.slint\""),
            "{error:?}"
        );
        assert_eq!(
            error.notes,
            ["this binary's library has no `@atria/nope.slint`"]
        );
        assert_eq!(
            error.help.as_deref(),
            Some("check the config with the shell that registers its service, or fix the name")
        );
    }

    #[test]
    fn an_invalid_span_has_no_place() {
        use i_slint_compiler::diagnostics::{SourceFileInner, SourceLocation};
        let file = std::sync::Arc::new(SourceFileInner::default());
        let at = SourceLocation {
            source_file: Some(file),
            span: i_slint_compiler::diagnostics::Span::default(),
        };
        assert_eq!(place(&at), None);
    }

    #[test]
    fn two_files_with_a_global_of_one_name_are_a_diagnostic_and_neither_is_exported() {
        let other = "export global Ticker { in property <string> text; }\nexport component Other inherits Window {}\n";
        let dir = fixture(&[
            (
                "shell.slint",
                "export { Bar } from \"bar.slint\";\nexport { Other } from \"other.slint\";\n",
            ),
            ("bar.slint", BAR_WITH_TICKER),
            ("other.slint", other),
        ]);
        let compiled = compile(dir.path(), &library()).unwrap();
        assert!(!globals_of(&compiled).contains(&"Ticker".to_owned()));
        let [conflict] = compiled.warnings.as_slice() else {
            panic!("{:?}", compiled.warnings);
        };
        let primary = conflict.primary.as_ref().unwrap();
        let place = primary.place.unwrap();
        assert!(place.line > 0 && place.end > place.start, "{conflict:?}");
        let [label] = conflict.labels.as_slice() else {
            panic!("{conflict:?}");
        };
        let mut files = [&primary.path, &label.span.path].map(|path| path.file_name().unwrap());
        files.sort();
        assert_eq!(files, ["bar.slint", "other.slint"]);
        assert_eq!(label.text, "also declared here");
        crate::check::assert_worded(conflict);
    }

    #[test]
    fn the_startup_split_gives_both_halves_the_configs_globals() {
        let hidden = format!(
            "{WINDOW}export component Hidden inherits LayerWindow {{ starts-hidden: true; }}\n"
        );
        let dir = fixture(&[
            (
                "shell.slint",
                "export { Bar } from \"bar.slint\";\nexport { Hidden } from \"hidden.slint\";\n",
            ),
            ("bar.slint", BAR_WITH_TICKER),
            ("hidden.slint", &hidden),
        ]);
        let split = startup_split(dir.path()).expect("a hidden window splits");
        for (half, names) in [(&split.first, ["Bar"]), (&split.deferred, ["Hidden"])] {
            let compiled = compile_exports(dir.path(), &library(), half).unwrap();
            assert_eq!(window_names(&compiled), names);
            assert!(
                globals_of(&compiled).contains(&"Ticker".to_owned()),
                "{half}"
            );
        }
    }
}
