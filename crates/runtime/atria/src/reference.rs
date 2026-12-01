//! The library reference: one Markdown page per global, struct, enum and component the
//! `@atria` library exports (`lib.slint`'s names, and everything a service's file declares),
//! written from the library's `.slint` files with Slint's parser.
//!
//! A comment is documentation when it sits directly above its declaration, with no blank line
//! between: the placement slint-lsp's hover shows, so one comment serves both the editor and these
//! pages. This module owns the parsing and the Markdown; where the pages are written and compared
//! is the binary's `docs` command and the tests.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use i_slint_compiler::{
    diagnostics::BuildDiagnostics,
    parser::{self, SyntaxKind, SyntaxNode},
};

use crate::config;
use crate::library::Library;

/// One generated Markdown page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// Where the page belongs, relative to the reference directory: `library/Sway.md`.
    pub path: PathBuf,
    /// The page's Markdown.
    pub markdown: String,
}

/// The library's entry file, whose exports are the library.
const ENTRY: &str = crate::library::ENTRY;

/// Every file of `library`, as (path, source), with `lists.slint` declaring the callbacks of every
/// row type: the library a config that imports everything sees.
pub(crate) fn library_files(library: &Library) -> Vec<(String, String)> {
    let files: Vec<(&str, &str)> = library.files().collect();
    let lists = crate::services::lists::source(
        &files
            .iter()
            .copied()
            .filter(|(path, _)| *path != ENTRY)
            .collect::<Vec<_>>(),
    );
    files
        .iter()
        .map(|(path, source)| ((*path).to_owned(), (*source).to_owned()))
        .chain([(crate::services::lists::FILE.to_owned(), lists)])
        .collect()
}

/// The example configs that import each library name: the name, then the examples' directories as
/// `examples/features/audio` writes them.
pub(crate) type Examples = BTreeMap<String, BTreeSet<String>>;

/// The how-to pages that list a global in their `Reference:` line, by the global's name: each as
/// (file name, title).
pub(crate) type HowTos = BTreeMap<String, Vec<(String, String)>>;

/// A global's page names this many examples; the rest are counted.
const EXAMPLES_SHOWN: usize = 4;

/// What the configs under `root`, an `examples` directory (the complete examples and `features/*`),
/// import from the library. A directory that isn't there imports nothing.
pub(crate) fn examples_of(root: &Path, library: &Library) -> Examples {
    let mut directories: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.file_name() != Some(OsStr::new("features")))
        .collect();
    if let Ok(features) = std::fs::read_dir(root.join("features")) {
        directories.extend(features.flatten().map(|entry| entry.path()));
    }
    let mut examples = Examples::new();
    for directory in directories.iter().filter(|directory| directory.is_dir()) {
        let Ok(relative) = directory.strip_prefix(root) else {
            continue;
        };
        let label = format!("examples/{}", relative.display());
        for name in config::library_imports(directory, library) {
            examples.entry(name).or_default().insert(label.clone());
        }
    }
    examples
}

/// The global names that the `Reference:` line of a how-to page links, as
/// `](../reference/library/Name.md)`.
fn referenced_globals(page: &str) -> Vec<&str> {
    const LINK: &str = "](../reference/library/";
    let mut names = Vec::new();
    for line in page.lines().filter(|line| line.starts_with("Reference:")) {
        for part in line.split(LINK).skip(1) {
            if let Some((name, _)) = part.split_once(".md)") {
                names.push(name);
            }
        }
    }
    names
}

/// The how-to pages in `dir` (`docs/guide/how-to`), by the globals they reference. A directory
/// that isn't there has none.
pub(crate) fn how_tos_of(dir: &Path) -> HowTos {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new("md")))
        .collect();
    files.sort();
    let mut how_tos = HowTos::new();
    for path in files {
        let (Some(file), Ok(text)) = (
            path.file_name().and_then(OsStr::to_str),
            std::fs::read_to_string(&path),
        ) else {
            continue;
        };
        let Some(title) = text.lines().find_map(|line| line.strip_prefix("# ")) else {
            continue;
        };
        for name in referenced_globals(&text) {
            let entry = how_tos.entry(name.to_owned()).or_default();
            if !entry.iter().any(|(known, _)| known == file) {
                entry.push((file.to_owned(), title.trim().to_owned()));
            }
        }
    }
    how_tos
}

#[derive(Debug)]
enum Kind {
    Global,
    Component { inherits: Option<String> },
    Struct { fields: Vec<Field> },
    Enum { values: Vec<Field> },
}

#[derive(Debug)]
struct Item {
    name: String,
    /// The file that declares it.
    file: String,
    /// The file a config imports it from: `lib.slint` for the framework's names, else `file`.
    import_from: String,
    doc: String,
    kind: Kind,
    properties: Vec<Property>,
    callbacks: Vec<Callable>,
    functions: Vec<Callable>,
}

#[derive(Debug)]
struct Field {
    name: String,
    ty: String,
    doc: String,
}

#[derive(Debug)]
struct Property {
    name: String,
    direction: String,
    ty: String,
    default: String,
    doc: String,
}

/// A callback or a public function.
#[derive(Debug)]
struct Callable {
    name: String,
    /// Whether it is a `pure` callback or function: a query, which reads and changes nothing.
    pure: bool,
    signature: String,
    doc: String,
}

/// Every page of the library reference for the library `files` (path, source), the entry file
/// included, the index that lists them and the page of events. A global's page says which of the
/// `examples` import it and which of the `how_tos` use it.
pub(crate) fn pages(files: &[(&str, &str)], examples: &Examples, how_tos: &HowTos) -> Vec<Page> {
    let items = items(files);
    let names: BTreeSet<&str> = items.iter().map(|item| item.name.as_str()).collect();
    let mut pages: Vec<Page> = items
        .iter()
        .map(|item| Page {
            path: PathBuf::from(format!("library/{}.md", item.name)),
            markdown: page(
                item,
                &names,
                examples.get(&item.name),
                how_tos.get(&item.name),
            ),
        })
        .collect();
    pages.push(Page {
        path: PathBuf::from("library/events.md"),
        markdown: events(&items),
    });
    pages.push(Page {
        path: PathBuf::from("library/README.md"),
        markdown: index(&items),
    });
    pages
}

/// What the library has no documentation for: its exported items, and the properties, callbacks,
/// public functions, fields and enum variants they have.
#[cfg(test)]
pub(crate) fn undocumented(files: &[(&str, &str)]) -> Vec<String> {
    let mut missing = Vec::new();
    for item in items(files) {
        let at = |what: &str| format!("{}: {}{what}", item.file, item.name);
        if item.doc.is_empty() {
            missing.push(at(""));
        }
        let members = item
            .properties
            .iter()
            .map(|member| (&member.name, &member.doc))
            .chain(
                item.callbacks
                    .iter()
                    .chain(&item.functions)
                    .map(|member| (&member.signature, &member.doc)),
            )
            .chain(match &item.kind {
                Kind::Struct { fields: members } | Kind::Enum { values: members } => members
                    .iter()
                    .map(|member| (&member.name, &member.doc))
                    .collect(),
                _ => Vec::new(),
            });
        for (name, doc) in members {
            if doc.is_empty() {
                missing.push(at(&format!(".{name}")));
            }
        }
    }
    missing
}

/// The names the entry file exports, and every export of a file it re-exports with `export *`,
/// which may re-export in turn.
fn entry_exports(files: &[(&str, &str)]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    add_exported(files, ENTRY, &mut names);
    names
}

/// The files the entry file takes names from: the framework's.
fn framework_files<'a>(files: &[(&'a str, &str)]) -> BTreeSet<&'a str> {
    let Some((_, source)) = files.iter().find(|(file, _)| *file == ENTRY) else {
        return BTreeSet::new();
    };
    let modules: BTreeSet<String> = exports(&parse(source))
        .iter()
        .filter_map(|list| list.child_node(SyntaxKind::ExportModule))
        .filter_map(|module| module.child_token(SyntaxKind::StringLiteral))
        .map(|module| module.text().trim_matches('"').to_owned())
        .collect();
    files
        .iter()
        .map(|(file, _)| *file)
        .filter(|file| modules.contains(*file))
        .collect()
}

fn add_exported(files: &[(&str, &str)], path: &str, names: &mut BTreeSet<String>) {
    let Some((_, source)) = files.iter().find(|(file, _)| *file == path) else {
        return;
    };
    let document = parse(source);
    names.extend(
        declarations(&document)
            .into_iter()
            .map(|(declaration, _)| name_of(&declaration)),
    );
    for list in exports(&document) {
        let mut specifiers = false;
        for specifier in list
            .children()
            .filter(|node| node.kind() == SyntaxKind::ExportSpecifier)
        {
            specifiers = true;
            if let Some(identifier) = child_text(&specifier, SyntaxKind::ExportIdentifier) {
                names.insert(identifier);
            }
        }
        let module = list
            .child_node(SyntaxKind::ExportModule)
            .and_then(|node| node.child_token(SyntaxKind::StringLiteral));
        if let Some(module) = module {
            let module = module.text().trim_matches('"');
            if !specifiers {
                add_exported(files, module, names);
            }
        }
    }
}

fn parse(source: &str) -> SyntaxNode {
    parser::parse(source.to_owned(), None, &mut BuildDiagnostics::default())
}

fn exports(document: &SyntaxNode) -> Vec<SyntaxNode> {
    document
        .children()
        .filter(|node| node.kind() == SyntaxKind::ExportsList)
        .collect()
}

/// The declarations a file exports, with the `export` node that carries their comment.
fn declarations(document: &SyntaxNode) -> Vec<(SyntaxNode, SyntaxNode)> {
    exports(document)
        .into_iter()
        .flat_map(|list| {
            list.children()
                .filter(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::Component
                            | SyntaxKind::StructDeclaration
                            | SyntaxKind::EnumDeclaration
                    )
                })
                .map(|declaration| (declaration, list.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The text of the child node of `kind`.
fn child_text(node: &SyntaxNode, kind: SyntaxKind) -> Option<String> {
    node.child_node(kind).map(|child| child.text().to_string())
}

fn name_of(declaration: &SyntaxNode) -> String {
    child_text(declaration, SyntaxKind::DeclaredIdentifier).unwrap_or_default()
}

/// The library's items: what the entry file exports, and everything a service's file declares,
/// which a config imports from that file.
fn items(files: &[(&str, &str)]) -> Vec<Item> {
    let from_entry = entry_exports(files);
    let framework = framework_files(files);
    let mut items = Vec::new();
    for (path, source) in files.iter().filter(|(path, _)| *path != ENTRY) {
        for (declaration, export) in declarations(&parse(source)) {
            let name = name_of(&declaration);
            let framework_name = from_entry.contains(&name);
            if !framework_name && framework.contains(path) {
                continue;
            }
            let mut item = Item {
                import_from: if framework_name { ENTRY } else { path }.to_owned(),
                name,
                file: (*path).to_owned(),
                doc: doc_of(&export),
                kind: Kind::Global,
                properties: Vec::new(),
                callbacks: Vec::new(),
                functions: Vec::new(),
            };
            match declaration.kind() {
                SyntaxKind::Component => component(&declaration, &mut item),
                SyntaxKind::StructDeclaration => {
                    item.kind = Kind::Struct {
                        fields: fields(&declaration),
                    }
                }
                _ => {
                    item.kind = Kind::Enum {
                        values: declaration
                            .children()
                            .filter(|node| node.kind() == SyntaxKind::EnumValue)
                            .map(|node| Field {
                                name: node.text().to_string(),
                                ty: String::new(),
                                doc: doc_of(&node),
                            })
                            .collect(),
                    };
                }
            }
            items.push(item);
        }
    }
    items
}

fn component(declaration: &SyntaxNode, item: &mut Item) {
    let Some(element) = declaration.child_node(SyntaxKind::Element) else {
        return;
    };
    let is_global = declaration
        .child_token(SyntaxKind::Identifier)
        .is_some_and(|token| token.text() == "global");
    if !is_global {
        let inherits = element
            .child_node(SyntaxKind::QualifiedName)
            .map(|name| name.text().to_string().trim().to_owned());
        item.kind = Kind::Component { inherits };
    }
    for member in element.children() {
        match member.kind() {
            SyntaxKind::PropertyDeclaration => {
                if let Some(property) = property(&member) {
                    item.properties.push(property);
                }
            }
            SyntaxKind::CallbackDeclaration => item.callbacks.push(callback(&member)),
            SyntaxKind::Function => {
                let is_public = member
                    .children_with_tokens()
                    .any(|part| matches!(&part, parser::NodeOrToken::Token(token) if token.text() == "public"));
                if is_public {
                    item.functions.push(function(&member));
                }
            }
            _ => {}
        }
    }
}

fn property(node: &SyntaxNode) -> Option<Property> {
    let direction = node
        .child_token(SyntaxKind::Identifier)
        .map(|token| token.text().to_string())
        .filter(|text| matches!(text.as_str(), "in" | "out" | "in-out"))?;
    Some(Property {
        name: name_of(node),
        direction,
        ty: node
            .child_node(SyntaxKind::Type)
            .map(|ty| squash(&ty.text().to_string()))
            .unwrap_or_default(),
        default: node
            .child_node(SyntaxKind::BindingExpression)
            .map(|binding| squash(binding.text().to_string().trim_end().trim_end_matches(';')))
            .unwrap_or_default(),
        doc: doc_of(node),
    })
}

fn callback(node: &SyntaxNode) -> Callable {
    let name = name_of(node);
    let parameters: Vec<String> = node
        .children()
        .filter(|parameter| parameter.kind() == SyntaxKind::CallbackDeclarationParameter)
        .map(|parameter| parameter_text(&parameter))
        .collect();
    let pure = has_token(node, "pure");
    let keyword = if pure { "pure callback" } else { "callback" };
    Callable {
        signature: signature(keyword, &name, &parameters, node),
        name,
        pure,
        doc: doc_of(node),
    }
}

fn function(node: &SyntaxNode) -> Callable {
    let name = name_of(node);
    let parameters: Vec<String> = node
        .children()
        .filter(|parameter| parameter.kind() == SyntaxKind::ArgumentDeclaration)
        .map(|parameter| parameter_text(&parameter))
        .collect();
    let pure = has_token(node, "pure");
    let keyword = if pure { "pure function" } else { "function" };
    Callable {
        signature: signature(keyword, &name, &parameters, node),
        name,
        pure,
        doc: doc_of(node),
    }
}

fn has_token(node: &SyntaxNode, text: &str) -> bool {
    node.children_with_tokens()
        .any(|part| matches!(&part, parser::NodeOrToken::Token(token) if token.text() == text))
}

/// `name: type`, or the type alone for a parameter that has no name.
fn parameter_text(parameter: &SyntaxNode) -> String {
    let ty = parameter
        .child_node(SyntaxKind::Type)
        .map(|ty| squash(&ty.text().to_string()))
        .unwrap_or_default();
    match child_text(parameter, SyntaxKind::DeclaredIdentifier)
        .or_else(|| commented_name(parameter))
    {
        Some(name) => format!("{name}: {ty}"),
        None => ty,
    }
}

fn signature(keyword: &str, name: &str, parameters: &[String], node: &SyntaxNode) -> String {
    let mut text = format!("{keyword} {name}({})", parameters.join(", "));
    if let Some(returns) = node.child_node(SyntaxKind::ReturnType) {
        let _infallible = write!(text, " -> {}", squash(&returns.text().to_string()));
    }
    text
}

fn fields(declaration: &SyntaxNode) -> Vec<Field> {
    let Some(object) = declaration.child_node(SyntaxKind::ObjectType) else {
        return Vec::new();
    };
    object
        .children()
        .filter(|node| node.kind() == SyntaxKind::ObjectTypeMember)
        .map(|member| Field {
            name: member
                .child_token(SyntaxKind::Identifier)
                .map(|token| token.text().to_string())
                .unwrap_or_default(),
            ty: member
                .child_node(SyntaxKind::Type)
                .map(|ty| squash(&ty.text().to_string()))
                .unwrap_or_default(),
            doc: doc_of(&member),
        })
        .collect()
}

/// The name a callback's parameter carries as a comment, `/* name */ string`: the form this library
/// uses where a callback's parameters have no names.
fn commented_name(parameter: &SyntaxNode) -> Option<String> {
    let mut previous = parameter.prev_sibling_or_token();
    while let Some(element) = previous {
        let token = element.as_token()?;
        match token.kind() {
            SyntaxKind::Whitespace => {}
            SyntaxKind::Comment => {
                let name = token.text().strip_prefix("/*")?.strip_suffix("*/")?.trim();
                return Some(name.split_whitespace().collect::<Vec<_>>().join("-"));
            }
            _ => return None,
        }
        previous = element.prev_sibling_or_token();
    }
    None
}

/// `text` with every run of whitespace as one space.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The comment lines directly above `node`, without their markers, one per line. A comment after
/// code on the same line belongs to that code, and a blank line ends the block.
fn doc_of(node: &SyntaxNode) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut has_doc_line = false;
    let mut previous = node.prev_sibling_or_token();
    while let Some(element) = previous {
        let Some(token) = element.as_token() else {
            break;
        };
        let text = token.text();
        match token.kind() {
            SyntaxKind::Whitespace if text.matches('\n').count() <= 1 => {}
            SyntaxKind::Comment => {
                let own_line = token.prev_sibling_or_token().is_none_or(|before| {
                    before.as_token().is_some_and(|before| {
                        before.kind() == SyntaxKind::Whitespace && before.text().contains('\n')
                    })
                });
                if !own_line {
                    break;
                }
                let is_doc_line = text.starts_with("///") || text.starts_with("/**");
                // a plain note above a doc comment is for the maintainers, not the page
                if has_doc_line && !is_doc_line {
                    break;
                }
                has_doc_line |= is_doc_line;
                lines.push(comment_text(text));
            }
            _ => break,
        }
        previous = element.prev_sibling_or_token();
    }
    lines.reverse();
    lines.join("\n")
}

fn comment_text(comment: &str) -> String {
    if let Some(block) = comment.strip_prefix("/*") {
        return squash(block.strip_suffix("*/").unwrap_or(block));
    }
    let line = comment.trim_start_matches('/');
    line.strip_prefix(' ').unwrap_or(line).trim_end().to_owned()
}

fn page(
    item: &Item,
    names: &BTreeSet<&str>,
    shown_in: Option<&BTreeSet<String>>,
    how_tos: Option<&Vec<(String, String)>>,
) -> String {
    let mut page = String::new();
    let kind = match &item.kind {
        Kind::Global => "A global",
        Kind::Component { .. } => "A component",
        Kind::Struct { .. } => "A struct",
        Kind::Enum { .. } => "An enum",
    };
    let _infallible = writeln!(page, "# {}\n", item.name);
    let _infallible = writeln!(
        page,
        "{kind} of the `@atria` library, declared in `{}`.\n",
        item.file
    );
    let is_global = matches!(item.kind, Kind::Global);
    let (doc, handlers) = if is_global {
        split_handlers(&item.doc)
    } else {
        (item.doc.clone(), Vec::new())
    };
    if !doc.is_empty() {
        let _infallible = writeln!(page, "{doc}\n");
    }
    if !is_global {
        page.push_str(&import_block(item));
    }
    match &item.kind {
        Kind::Component {
            inherits: Some(base),
        } => {
            let _infallible = writeln!(page, "Inherits {}.\n", type_text(base, names));
        }
        Kind::Struct { fields } if !fields.is_empty() => {
            page.push_str("## Fields\n\n| Field | Type | Description |\n|---|---|---|\n");
            for field in fields {
                let _infallible = writeln!(
                    page,
                    "| `{}` | {} | {} |",
                    field.name,
                    type_text(&field.ty, names),
                    cell(&field.doc)
                );
            }
            page.push('\n');
        }
        Kind::Enum { values } => {
            page.push_str("## Values\n\n");
            for value in values {
                let _infallible = write!(page, "- `{}`", value.name);
                if !value.doc.is_empty() {
                    let _infallible = write!(page, ": {}", squash(&value.doc));
                }
                page.push('\n');
            }
            page.push('\n');
        }
        _ => {}
    }
    properties_table(item, names, &mut page);
    if is_global {
        by_verb(item, &handlers, &mut page);
        page.push_str("## Use\n\n");
        page.push_str(&import_block(item));
        if let Some(shown_in) = shown_in {
            page.push_str(&shown_in_line(&item.name, shown_in));
        }
        if let Some(how_tos) = how_tos.filter(|how_tos| !how_tos.is_empty()) {
            let links: Vec<String> = how_tos
                .iter()
                .map(|(file, title)| format!("[{title}](../../how-to/{file})"))
                .collect();
            let _infallible = writeln!(page, "How-to: {}.\n", links.join(", "));
        }
    }
    for (title, members) in [
        ("Callbacks", &item.callbacks),
        ("Functions", &item.functions),
    ] {
        if members.is_empty() || is_global {
            continue;
        }
        let _infallible = writeln!(page, "## {title}\n\n| Signature | Description |\n|---|---|");
        for member in members {
            let _infallible = writeln!(
                page,
                "| {} | {} |",
                code_cell(&member.signature),
                cell(&member.doc)
            );
        }
        page.push('\n');
    }
    page.truncate(page.trim_end().len());
    page.push('\n');
    page
}

fn import_block(item: &Item) -> String {
    format!(
        "```slint\nimport {{ {} }} from \"@atria/{}\";\n```\n\n",
        item.name, item.import_from
    )
}

/// The last paragraph of a doc when it names the kind of an action (`A setter on `x`.` or
/// `A command.`), as (the doc without it, the kind).
fn action_kind(doc: &str) -> (&str, String) {
    let (rest, last) = doc.rsplit_once("\n\n").unwrap_or(("", doc));
    for kind in ["setter", "command"] {
        if let Some(tail) = last
            .strip_prefix("A ")
            .and_then(|text| text.strip_prefix(kind))
            .filter(|tail| tail.starts_with(['.', ' ']))
        {
            return (rest, format!("{kind}{}", tail.trim_end_matches('.')));
        }
    }
    (doc, String::new())
}

/// A global's callbacks and functions by what a config does with them: the queries it reads (the
/// pure ones, `-attempt` included), the actions it calls, and the events it handles. The
/// `activity-` callbacks are an element's, not for configs.
fn by_verb(item: &Item, handlers: &[(String, String)], page: &mut String) {
    let members = item.callbacks.iter().chain(&item.functions);
    let public = || {
        members
            .clone()
            .filter(|member| !member.name.starts_with("activity-"))
    };
    let queries: Vec<&Callable> = public().filter(|member| member.pure).collect();
    if !queries.is_empty() {
        page.push_str("## Queries\n\n| Signature | Description |\n|---|---|\n");
        for query in queries {
            let _infallible = writeln!(
                page,
                "| {} | {} |",
                code_cell(&query.signature),
                cell(&query.doc)
            );
        }
        page.push('\n');
    }
    let actions: Vec<&Callable> = public().filter(|member| !member.pure).collect();
    if !actions.is_empty() {
        let rows: Vec<(&Callable, &str, String)> = actions
            .into_iter()
            .map(|action| {
                let (doc, kind) = action_kind(&action.doc);
                (action, doc, kind)
            })
            .collect();
        // A global whose actions name no kind has no column for it.
        let kinds = rows.iter().any(|(_, _, kind)| !kind.is_empty());
        page.push_str(if kinds {
            "## Actions\n\n| Signature | Kind | Description |\n|---|---|---|\n"
        } else {
            "## Actions\n\n| Signature | Description |\n|---|---|\n"
        });
        for (action, doc, kind) in rows {
            let kind = if kinds {
                format!(" {kind} |")
            } else {
                String::new()
            };
            let _infallible = writeln!(
                page,
                "| {} |{kind} {} |",
                code_cell(&action.signature),
                cell(doc)
            );
        }
        page.push('\n');
    }
    if !handlers.is_empty() {
        page.push_str(
            "## Events\n\nA window gets an event by declaring its handler as a public callback.\n\n\
             | Handler | When |\n|---|---|\n",
        );
        for (signature, description) in handlers {
            let _infallible =
                writeln!(page, "| {} | {} |", code_cell(signature), cell(description));
        }
        page.push('\n');
    }
}

/// The properties table of `item`, with a Default column only when some property has a default.
fn properties_table(item: &Item, names: &BTreeSet<&str>, page: &mut String) {
    if item.properties.is_empty() {
        return;
    }
    let defaults = item
        .properties
        .iter()
        .any(|property| !property.default.is_empty());
    page.push_str("## Properties\n\n| Name | Direction | Type |");
    page.push_str(if defaults {
        " Default | Description |\n|---|---|---|---|---|\n"
    } else {
        " Description |\n|---|---|---|---|\n"
    });
    for property in &item.properties {
        let default = match (defaults, property.default.is_empty()) {
            (false, _) => String::new(),
            (true, true) => " |".to_owned(),
            (true, false) => format!(" {} |", code_cell(&property.default)),
        };
        let _infallible = writeln!(
            page,
            "| `{}` | `{}` | {} |{default} {} |",
            property.name,
            property.direction,
            type_text(&property.ty, names),
            cell(&property.doc)
        );
    }
    page.push('\n');
}

/// The sentence that names the examples importing the global `name`: its own feature config
/// first, then the complete examples (`examples/*` outside `examples/features/`), then the other
/// features, as many as [`EXAMPLES_SHOWN`] and a count.
fn shown_in_line(name: &str, examples: &BTreeSet<String>) -> String {
    let own = format!("examples/features/{}", kebab_case(name));
    let mut ordered: Vec<&String> = examples.iter().collect();
    ordered.sort_by_key(|example| (**example != own, example.starts_with("examples/features/")));
    let listed: Vec<String> = ordered
        .into_iter()
        .take(EXAMPLES_SHOWN)
        .map(|example| format!("`{example}`"))
        .collect();
    let mut line = format!("Shown in {}", listed.join(", "));
    let more = examples.len().saturating_sub(EXAMPLES_SHOWN);
    if more > 0 {
        let _infallible = write!(line, " and {more} more");
    }
    line.push_str(".\n\n");
    line
}

/// `AudioProfiles` as `audio-profiles`, the name of its feature config.
fn kebab_case(name: &str) -> String {
    let mut kebab = String::new();
    for character in name.chars() {
        if character.is_uppercase() && !kebab.is_empty() {
            kebab.push('-');
        }
        kebab.extend(character.to_lowercase());
    }
    kebab
}

/// A table cell: lines joined, a blank line as a break, `|` escaped.
fn cell(doc: &str) -> String {
    let mut cell = String::new();
    for line in doc.lines() {
        if line.trim().is_empty() {
            cell.push_str("<br><br>");
        } else {
            if !cell.is_empty() && !cell.ends_with("<br>") {
                cell.push(' ');
            }
            cell.push_str(&line.replace('|', "\\|"));
        }
    }
    cell
}

fn code_cell(text: &str) -> String {
    format!("`{}`", text.replace('|', "\\|"))
}

/// A Slint type as Markdown: names of library types link to their page.
fn type_text(ty: &str, names: &BTreeSet<&str>) -> String {
    if ty.is_empty() {
        return String::new();
    }
    if ty.contains(['{', '(']) {
        return code_cell(ty);
    }
    let mut text = String::new();
    let mut word = String::new();
    for character in ty.chars().chain(std::iter::once(' ')) {
        if character.is_alphanumeric() || character == '-' || character == '_' {
            word.push(character);
            continue;
        }
        if !word.is_empty() {
            if names.contains(word.as_str()) {
                let _infallible = write!(text, "[`{word}`]({word}.md)");
            } else {
                let _infallible = write!(text, "`{word}`");
            }
            word.clear();
        }
        match character {
            '[' | ']' => {
                text.push('\\');
                text.push(character);
            }
            ' ' => {}
            other => text.push(other),
        }
    }
    text
}

/// The first sentence of `doc`, on one line.
fn summary(doc: &str) -> String {
    let flat = squash(doc);
    match flat.split_once(". ") {
        Some((first, _)) => format!("{first}."),
        None => flat,
    }
}

/// The marker the services' event docs write above a global's callbacks
/// (`atria-core`'s `definition::slint`).
const HANDLERS_MARKER: &str = "A window gets these events by declaring their callbacks:";

/// `doc` without its handler list, and the handlers in it as (signature, description): the
/// entries that follow the marker, each a list item with the callback in code and the indented
/// paragraphs under it.
fn split_handlers(doc: &str) -> (String, Vec<(String, String)>) {
    let mut handlers: Vec<(String, String)> = Vec::new();
    let lines: Vec<&str> = doc.lines().collect();
    let Some(start) = lines.iter().position(|line| *line == HANDLERS_MARKER) else {
        return (doc.to_owned(), handlers);
    };
    let mut end = lines.len();
    for (at, line) in lines.iter().enumerate().skip(start + 1) {
        if let Some(entry) = line.strip_prefix("- `") {
            let signature = entry
                .split_once('`')
                .map_or(entry, |(signature, _)| signature);
            let signature = signature.strip_prefix("callback ").unwrap_or(signature);
            let signature = signature.strip_suffix(';').unwrap_or(signature);
            handlers.push((signature.to_owned(), String::new()));
        } else if line.trim().is_empty() {
        } else if line.starts_with(' ') {
            if let Some((_, description)) = handlers.last_mut() {
                if !description.is_empty() {
                    description.push(' ');
                }
                description.push_str(line.trim());
            }
        } else {
            end = at;
            break;
        }
    }
    let before = lines
        .iter()
        .take(start)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let after = lines
        .iter()
        .skip(end)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let rest = [before.trim_end(), after.trim_start()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (rest, handlers)
}

/// Every handler a window may declare, with the global whose event it answers.
fn events(items: &[Item]) -> String {
    let mut page = String::from(
        "# Events\n\nA window declares a handler by its name as a public callback, and the runtime calls it \
         when the global's event happens. Each row is the handler, the global that sends it and what it \
         means; the global's page has the rest.\n\n| Handler | Global | When |\n|---|---|---|\n",
    );
    for item in items {
        for (signature, description) in split_handlers(&item.doc).1 {
            let _infallible = writeln!(
                page,
                "| {} | [`{}`]({}.md) | {} |",
                code_cell(&signature),
                item.name,
                item.name,
                cell(&description)
            );
        }
    }
    page
}

/// What an element's doc says when it belongs in a `Logic` window (`atria-core`'s
/// `definition::slint`).
const LOGIC_ONLY: &str = "Place it in a `Logic` window:";

fn index(items: &[Item]) -> String {
    let mut by_file: BTreeMap<&str, Vec<&Item>> = BTreeMap::new();
    for item in items {
        by_file.entry(&item.file).or_default().push(item);
    }
    let mut page = String::from(
        "# The `@atria` library\n\nEvery global, struct, enum and window type a config imports, one page each, \
         written from the doc comments of the library's `.slint` files. The framework's names (`LayerWindow`, \
         `Shell`, `Lists`, …) come from `@atria/lib.slint`; a service's come from its own file, such as \
         `@atria/audio.slint`, so a config parses only the services it names. Grouped by the file that \
         declares them. [Events](events.md) lists the handlers a window may declare. A global's page names the examples that \
         import it, as paths in the repository's `examples/`; the package has them in `share/atria/examples`.\n",
    );
    for (file, items) in by_file {
        let _infallible = writeln!(page, "\n## {file}\n");
        for item in items {
            let _infallible = writeln!(
                page,
                "- [`{}`]({}.md): {}",
                item.name,
                item.name,
                summary(&item.doc)
            );
        }
    }
    let _infallible = writeln!(
        page,
        "\n## Elements for a `Logic` window\n\nThese elements must work while no layer window is shown, so a \
         config places them in a `Logic` window.\n"
    );
    for item in items.iter().filter(|item| item.doc.contains(LOGIC_ONLY)) {
        let _infallible = writeln!(page, "- [`{}`]({}.md)", item.name, item.name);
    }
    page
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::Shell;

    fn library() -> Library {
        Shell::builder().build().unwrap().registry.library()
    }

    fn files(library: &Library) -> Vec<(String, String)> {
        library_files(library)
    }

    fn borrowed(files: &[(String, String)]) -> Vec<(&str, &str)> {
        files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect()
    }

    fn reference_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide/reference")
    }

    #[test]
    #[ignore = "needs docs/guide/reference/library and examples/"]
    fn the_committed_pages_are_what_the_library_generates() {
        let dir = reference_dir().join("library");
        let library = library();
        let examples = examples_of(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples"),
            &library,
        );
        let how_tos =
            how_tos_of(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide/how-to"));
        let files = files(&library);
        let pages = pages(&borrowed(&files), &examples, &how_tos);
        if std::env::var_os("ATRIA_TEST_BLESS").is_some() {
            std::fs::create_dir_all(&dir).unwrap();
            for entry in std::fs::read_dir(&dir).unwrap() {
                std::fs::remove_file(entry.unwrap().path()).unwrap();
            }
            for page in &pages {
                std::fs::write(reference_dir().join(&page.path), &page.markdown).unwrap();
            }
        }
        let mut stale = Vec::new();
        for page in &pages {
            let committed =
                std::fs::read_to_string(reference_dir().join(&page.path)).unwrap_or_default();
            if committed != page.markdown {
                stale.push(page.path.display().to_string());
            }
        }
        let committed = std::fs::read_dir(&dir).map_or(0, Iterator::count);
        assert!(
            stale.is_empty() && committed == pages.len(),
            "the library reference is out of date ({stale:?}, {committed} committed of {}): run \
             tools/update-reference.sh",
            pages.len()
        );
    }

    #[test]
    fn the_events_page_lists_the_services_events() {
        let files = files(&library());
        let page = events(&items(&borrowed(&files)));
        assert!(
            page.contains("| `audio-sink-changed(volume: float, muted: bool)` |"),
            "{page}"
        );
        assert!(
            page.contains("The default output's volume or mute changed"),
            "{page}"
        );
    }

    #[test]
    fn the_index_lists_the_elements_that_belong_in_a_logic_window() {
        let files = files(&library());
        let page = index(&items(&borrowed(&files)));
        let (_, section) = page
            .split_once("## Elements for a `Logic` window")
            .unwrap_or_default();
        for name in [
            "NotificationServer",
            "GammaLease",
            "PadPointer",
            "InputMethodKeyboard",
            "PowerBatteryAlert",
        ] {
            assert!(
                section.contains(&format!("[`{name}`]({name}.md)")),
                "{name}: {page}"
            );
        }
        assert!(!section.contains("[`Audio`]"), "{section}");
    }

    #[test]
    fn the_index_lists_what_the_parser_finds_in_every_service_file() {
        let library = library();
        for (path, source) in library.files() {
            let parsed: Vec<_> = declarations(&parse(source))
                .iter()
                .map(|(declaration, _)| name_of(declaration))
                .collect();
            assert_eq!(crate::library::exported_names(source), parsed, "{path}");
        }
    }

    /// Every service's file compiles with the pinned compiler, as the config's compiler serves
    /// it, and declares its global.
    #[test]
    fn every_service_file_compiles_and_declares_its_global() {
        let shell = Shell::builder().build().unwrap();
        let library = std::rc::Rc::new(shell.registry.library());
        for (global, _) in shell.registry.tables().globals() {
            let file = library.file_of(global).unwrap().to_owned();
            let compiled = config::compile_source(
                &format!(
                    "import {{ {global} }} from \"@atria/{file}\";\n\
                     export {{ {global} }}\n\
                     export component Probe inherits Window {{ }}\n"
                ),
                &library,
            )
            .unwrap_or_else(|errors| panic!("{file}: {errors:?}"));
            let probe = compiled.windows.first().unwrap();
            assert!(
                probe.global_properties_and_callbacks(global).is_some(),
                "{file} declares no global {global}"
            );
        }
    }

    #[test]
    fn every_exported_item_and_member_is_documented() {
        let files = files(&library());
        let missing = undocumented(&borrowed(&files));
        assert!(
            missing.is_empty(),
            "no doc comment on:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn the_entry_file_exports_every_framework_name_but_the_internal_ones() {
        // `Placement` is how `LayerWindow` hands its properties to the runtime, `FrameClock` is
        // `Appear`'s machinery, `BlurAreas` and `InputRegions` the elements': configs never name
        // them
        const INTERNAL: &[&str] = &["Placement", "FrameClock", "BlurAreas", "InputRegions"];
        let files = files(&library());
        let files = borrowed(&files);
        let exported = entry_exports(&files);
        let framework = framework_files(&files);
        assert!(framework.contains("window.slint"), "{framework:?}");
        for (path, source) in files.iter().filter(|(path, _)| framework.contains(path)) {
            for (declaration, _) in declarations(&parse(source)) {
                let name = name_of(&declaration);
                assert!(
                    exported.contains(&name) || INTERNAL.contains(&name.as_str()),
                    "{path} exports {name}, which lib.slint does not"
                );
            }
        }
        assert!(!exported.contains("Placement") && !exported.contains("FrameClock"));
        assert!(exported.contains("BlurArea") && exported.contains("InputRegion"));
        assert!(!exported.contains("BlurAreas") && !exported.contains("InputRegions"));
    }

    #[test]
    fn a_global_page_names_the_examples_that_import_it_and_counts_the_rest() {
        let files = [
            (ENTRY, "export { A, S } from \"a.slint\";"),
            (
                "a.slint",
                "/// A global.\nexport global A {}\n/// A struct.\nexport struct S { x: int }",
            ),
        ];
        let mut examples = Examples::new();
        let names = ["a", "b", "c", "d", "e", "f"].map(|name| format!("examples/features/{name}"));
        examples.insert(
            "A".into(),
            names
                .into_iter()
                .chain(["examples/full".to_owned()])
                .collect(),
        );
        examples.insert("S".into(), BTreeSet::from(["examples/full".to_owned()]));
        let pages = pages(&files, &examples, &HowTos::new());
        let markdown = |name: &str| {
            let path = PathBuf::from(format!("library/{name}.md"));
            pages
                .iter()
                .find(|page| page.path == path)
                .unwrap()
                .markdown
                .clone()
        };
        assert!(
            markdown("A").contains(
                "Shown in `examples/features/a`, `examples/full`, `examples/features/b`, \
                 `examples/features/c` and 3 more.\n"
            ),
            "{}",
            markdown("A")
        );
        assert!(!markdown("S").contains("Shown in"), "only globals say it");
    }

    #[test]
    fn the_events_page_lists_the_handlers_a_global_documents() {
        let files = [
            (ENTRY, "export { A } from \"a.slint\";"),
            (
                "a.slint",
                "/// A global.\n///\n/// A window gets these events by declaring their callbacks:\n///\n/// - `callback a-one(x: int);`\n///\n///   First,\n///   which goes on.\n///\n/// - `callback a-two();`\n///\n///   Second.\nexport global A {}",
            ),
        ];
        let pages = pages(&files, &Examples::new(), &HowTos::new());
        let events = pages
            .iter()
            .find(|page| page.path == Path::new("library/events.md"))
            .unwrap();
        assert!(
            events
                .markdown
                .contains("| `a-one(x: int)` | [`A`](A.md) | First, which goes on. |\n"),
            "{}",
            events.markdown
        );
        assert!(
            events
                .markdown
                .contains("| `a-two()` | [`A`](A.md) | Second. |\n")
        );
    }

    #[test]
    fn a_properties_table_without_defaults_has_no_default_column() {
        let files = [
            (ENTRY, "export { A, B } from \"a.slint\";"),
            (
                "a.slint",
                "/// Plain.\nexport global A {\n    /// One.\n    in property <int> one;\n}\n/// Set.\nexport global B {\n    /// One.\n    in property <int> one: 3;\n    /// Two.\n    in property <int> two;\n}",
            ),
        ];
        let pages = pages(&files, &Examples::new(), &HowTos::new());
        let page = |name: &str| {
            let path = format!("library/{name}.md");
            pages
                .iter()
                .find(|page| page.path == Path::new(&path))
                .unwrap()
                .markdown
                .clone()
        };
        let plain = page("A");
        assert!(!plain.contains("Default"), "{plain}");
        assert!(
            plain.contains("| `one` | `in` | `int` | One. |\n"),
            "{plain}"
        );
        let set = page("B");
        assert!(
            set.contains("| Name | Direction | Type | Default | Description |"),
            "{set}"
        );
    }

    fn global_page(source: &str, how_tos: &HowTos) -> String {
        let files = [
            (ENTRY, "export { A } from \"a.slint\";"),
            ("a.slint", source),
        ];
        let pages = pages(&files, &Examples::new(), how_tos);
        let page = pages
            .iter()
            .find(|page| page.path == Path::new("library/A.md"))
            .unwrap();
        page.markdown.clone()
    }

    #[test]
    fn a_global_page_has_a_section_for_each_verb() {
        let page = global_page(
            "/// A.\n///\n/// A window gets these events by declaring their callbacks:\n///\n/// - `callback a-one(x: int);`\n///\n///   First.\n///\n/// More.\nexport global A {\n    /// Read.\n    in property <int> one;\n    /// Asks.\n    pure callback ask(x: int) -> int;\n    /// Asks later.\n    pure callback go-attempt() -> int;\n    /// Sets.\n    ///\n    /// A setter on `x`.\n    callback set-it(x: int);\n    /// Does.\n    ///\n    /// A command.\n    callback run();\n    /// Internal.\n    pure callback activity-a() -> bool;\n}",
            &HowTos::new(),
        );
        let at = |text: &str| page.find(text).unwrap_or_else(|| panic!("{text}\n{page}"));
        assert!(at("## Properties") < at("## Queries"));
        assert!(at("## Queries") < at("## Actions"));
        assert!(at("## Actions") < at("## Events"));
        assert!(at("## Events") < at("import { A }"));
        assert!(
            page.contains("| `pure callback ask(x: int) -> int` | Asks. |\n"),
            "{page}"
        );
        assert!(
            page.contains("| `pure callback go-attempt() -> int` |"),
            "{page}"
        );
        assert!(
            page.contains("| `callback set-it(x: int)` | setter on `x` | Sets. |\n"),
            "{page}"
        );
        assert!(
            page.contains("| `callback run()` | command | Does. |\n"),
            "{page}"
        );
        assert!(page.contains("| `a-one(x: int)` | First. |\n"), "{page}");
        assert!(!page.contains("activity-a"), "{page}");
        assert!(!page.contains("A window gets these events"), "{page}");
        assert!(page.contains("A.\n\nMore.\n"), "{page}");
    }

    #[test]
    fn an_actions_table_has_a_kind_column_only_where_an_action_has_a_kind() {
        let page = global_page(
            "/// A.\nexport global A {\n    /// Shows.\n    callback show();\n    /// Hides.\n    callback hide();\n}",
            &HowTos::new(),
        );
        assert!(page.contains("| Signature | Description |\n"), "{page}");
        assert!(page.contains("| `callback show()` | Shows. |\n"), "{page}");
        assert!(!page.contains("Kind"), "{page}");
    }

    #[test]
    fn a_global_page_links_the_how_tos_that_reference_it() {
        let mut how_tos = HowTos::new();
        how_tos.insert(
            "A".into(),
            vec![
                ("mixer.md".into(), "A mixer".into()),
                ("dock.md".into(), "A dock".into()),
            ],
        );
        let page = global_page("/// A.\nexport global A {}", &how_tos);
        assert!(
            page.contains(
                "How-to: [A mixer](../../how-to/mixer.md), [A dock](../../how-to/dock.md).\n"
            ),
            "{page}"
        );
        assert!(!global_page("/// A.\nexport global A {}", &HowTos::new()).contains("How-to"));
    }

    #[test]
    fn how_tos_are_found_by_their_reference_line() {
        let dir = std::env::temp_dir().join(format!("atria-how-tos-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("mixer.md"),
            "# A mixer\n\nText.\n\nReference: [`Audio`](../reference/library/Audio.md), [`Clock`](../reference/library/Clock.md).\n",
        )
        .unwrap();
        std::fs::write(dir.join("bare.md"), "# Bare\n\nNo reference.\n").unwrap();
        let how_tos = how_tos_of(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            how_tos["Audio"],
            [("mixer.md".to_owned(), "A mixer".to_owned())]
        );
        assert_eq!(how_tos["Clock"].len(), 1);
        assert_eq!(how_tos.len(), 2);
    }

    #[test]
    fn a_comment_is_documentation_only_directly_above_its_declaration() {
        let source = "/// Detached.\n\nexport struct A {\n    x: int, // trailing\n    /// Own.\n    /// Two lines.\n    y: int,\n    // plain\n    z: int,\n    // note\n    /// Doc.\n    w: int,\n}\n";
        let files = [
            (ENTRY, "export { A } from \"a.slint\";"),
            ("a.slint", source),
        ];
        let items = items(&files);
        let [item] = items.as_slice() else {
            panic!("{items:?}")
        };
        assert_eq!(item.doc, "");
        let Kind::Struct { fields } = &item.kind else {
            panic!("{item:?}")
        };
        let docs: Vec<_> = fields.iter().map(|field| field.doc.as_str()).collect();
        assert_eq!(docs, ["", "Own.\nTwo lines.", "plain", "Doc."]);
    }
}
