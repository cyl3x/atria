//! The lints of `atria check`: pitfalls that compile fine but cost wakeups or behave wrongly,
//! found in the compiler's object tree of the config (`config::resolved`) against what the
//! services' definitions declare. They are warnings and never run at the shell's start. A comment
//! `// atria: allow(<rule>)` on the line of a finding or the line before silences that rule
//! there. The rules' names are public interface.
//!
//! The walk touches these compiler types, which a Slint upgrade may change: `object_tree`'s
//! `Document`, `Component`, `Element`, `BindingExpression` and `PropertyAnimation`;
//! `expression_tree`'s `Expression`, `Callable`, `TwoWayBinding` and `NamedReference`;
//! `diagnostics`' `SourceLocation`; and `parser`'s `syntax_nodes::PropertyAnimation`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::Path,
    rc::Rc,
    time::Duration,
};

use i_slint_compiler::{
    builtin_functions::BuiltinFunction,
    diagnostics::{ByteFormat, SourceLocation, Spanned},
    element_type::{ElementType, PropertyLookupMode},
    expression_tree::{BindingExpression, Callable, Expression},
    expression_types::Unit,
    langtype::{StructName, Type},
    namedreference::NamedReference,
    native_class::PropertyVisibility,
    object_tree::{Component, ElementRc, PropertyAnimation},
    parser::{SyntaxKind, syntax_nodes},
    source_path::SourcePath,
};

use atria_core::definition::{Callable as Declared, Definition, GlobalDef, PropertyId, RateAskDef};
use atria_core::runtime::Tables;
use atria_core::{Diagnostic, Severity, Span};

use tree::Places;
use view::{At, Files};

use crate::config::{self, Resolved};
use crate::library::Library;
use crate::services::nearest;

mod bindings;
mod cost;
mod demand;
mod events;
mod library_elements;
mod tree;
mod view;
mod windows;

/// A lint rule: its name is what `// atria: allow(<rule>)` takes and what the reference lists.
pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) group: Group,
    pub(crate) summary: &'static str,
    /// The GPU renderer draws what the software one leaves out, so `check --renderer gpu` skips
    /// the rule.
    pub(crate) software_renderer: bool,
}

/// The reference's sections.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    Demand,
    Events,
    Windows,
    Cost,
    Bindings,
    LibraryElements,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Self::Demand => "Demand",
            Self::Events => "Events",
            Self::Windows => "Windows",
            Self::Cost => "Cost",
            Self::Bindings => "Bindings and lists",
            Self::LibraryElements => "Library elements",
        }
    }
}

/// Every rule, in the reference's order.
pub(crate) const RULES: &[Rule] = &[
    demand::ACTIVITY_MISSING,
    demand::ACTIVITY_OUTSIDE_LOGIC,
    demand::QUERY_IN_HANDLER,
    events::EVENT_UNKNOWN,
    events::EVENT_SIGNATURE,
    windows::SHOWN_WHILE_STARTS_SHOWN,
    windows::SHOWN_WHILE_READS_WATCHED,
    windows::REVEAL_EDGE_WITHOUT_EDGE,
    windows::LOCK_TRANSPARENT,
    cost::TIMER_WHILE_HIDDEN,
    cost::TIMER_RESTARTED_WHILE_STOPPED,
    cost::SIZE_ANIMATED,
    cost::FOR_LONG,
    cost::MEASURE_WHILE_HIDDEN,
    cost::RATE_OVERRIDDEN,
    cost::TRANSFORM_NOT_DRAWN,
    cost::BACKDROP_BLUR_NOT_DRAWN,
    bindings::BOUND_ASSIGNED,
    bindings::LIST_FIELD_UNKNOWN,
    library_elements::SECRET_FIELD_HANDLER_REPLACED,
    library_elements::CLICK_AREA_HANDLER_REPLACED,
];

const REFERENCE_INTRO: &str = "Every rule of `atria check`, by the name `// atria: allow(<rule>)` takes. Each is a warning that `atria check --deny-warnings` turns into exit code 1. What each finds, an example and the fix are in the [lints guide](../lints.md); the names are stable like the rest of the public interface.";

/// The reference page of the rules.
pub(crate) fn reference_page() -> crate::Page {
    let mut markdown =
        format!("# Lints\n\n{REFERENCE_INTRO}\n\n| Rule | Group | Finds |\n|---|---|---|\n");
    for rule in RULES {
        let (name, group, summary) = (rule.name, rule.group.title(), rule.summary);
        let _infallible = writeln!(
            markdown,
            "| [`{name}`](../lints.md#{name}) | {group} | {summary} |"
        );
    }
    crate::Page {
        path: "lints.md".into(),
        markdown,
    }
}

/// The lints of the config in `dir` against the services `definitions`, whose names `tables`
/// looks up, in file and position order; none when it doesn't compile.
pub(crate) fn run<'a>(
    library: &Rc<Library>,
    definitions: impl IntoIterator<Item = &'a Definition>,
    tables: &Tables,
    dir: &Path,
    gpu: bool,
) -> Vec<Diagnostic> {
    let Some(resolved) = config::resolved(dir, library) else {
        return Vec::new();
    };
    let mut lints = Linter {
        globals: definitions
            .into_iter()
            .flat_map(|definition| &definition.globals)
            .collect(),
        tables,
        resolved: &resolved,
        places: Places::new(resolved.root_path()),
        found: Vec::new(),
        gpu,
    };
    lints.all();
    let files = lints.places.files;
    let mut found: Vec<Diagnostic> = lints
        .found
        .into_iter()
        .filter_map(|finding| diagnostic(&files, finding))
        .collect();
    found.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    found.dedup_by(|a, b| sort_key(a) == sort_key(b));
    found
}

/// What a rule found. `declaration` is a second place where an allow comment silences it.
struct Finding {
    rule: &'static str,
    at: Option<At>,
    declaration: Option<At>,
    message: String,
    help: String,
}

/// `None` without a place, outside the config's files, or when allowed.
fn diagnostic(files: &Files, finding: Finding) -> Option<Diagnostic> {
    let at = finding.at?;
    let file = files.files.get(at.file)?;
    if !file.config
        || allowed(files, at, finding.rule)
        || finding
            .declaration
            .is_some_and(|declaration| allowed(files, declaration, finding.rule))
    {
        return None;
    }
    Some(Diagnostic {
        severity: Severity::Warning,
        code: Some(finding.rule),
        message: finding.message,
        primary: Some(Span {
            path: file.path.clone(),
            place: Some(at.place),
        }),
        help: Some(finding.help),
    })
}

/// The order lints print in: file, line, column, rule, message, help.
fn sort_key(lint: &Diagnostic) -> impl Ord + '_ {
    let place = lint.primary.as_ref().and_then(|span| span.place);
    (
        lint.primary.as_ref().map(|span| span.path.as_path()),
        place.map_or(0, |place| place.line),
        place.map_or(0, |place| place.column),
        lint.code,
        &lint.message,
        lint.help.as_deref(),
    )
}

struct Linter<'a> {
    /// Every service's globals.
    globals: Vec<&'a GlobalDef>,
    tables: &'a Tables,
    resolved: &'a Resolved,
    places: Places,
    found: Vec<Finding>,
    /// The GPU renderer draws what the software one leaves out.
    gpu: bool,
}

/// A component reached from a window, and whether it sits under an `if` or a `for` over a
/// condition at some use: what it holds may not exist.
struct Reached {
    component: Rc<Component>,
    conditional: bool,
}

/// What a window shows of its own: its components, and whether it hides.
struct Window {
    component: Rc<Component>,
    reached: Vec<Reached>,
    showing: Showing,
    /// A `Logic`: it counts without a frame, and the only place for servers and agents.
    logic: bool,
}

impl<'a> Linter<'a> {
    fn all(&mut self) {
        let Some(root) = self.resolved.root() else {
            return;
        };
        let windows: Vec<Window> = root
            .exported_roots()
            .map(|component| Window {
                reached: reach(&component),
                showing: showing(&component),
                logic: is_logic(&component),
                component,
            })
            .collect();
        let placed: BTreeSet<String> = windows
            .iter()
            .flat_map(|window| &window.reached)
            .flat_map(|each| elements(&each.component))
            .filter_map(|element| self.activity_of(&element).map(|(name, _)| name.to_owned()))
            .collect();
        let followed = self.read_by_logic(&windows);
        let mut every_component: Vec<Rc<Component>> = Vec::new();
        for window in &windows {
            self.reveal_edge(&window.component);
            self.lock_transparent(&window.component);
            self.events(&window.component);
            self.rate_overridden(&window.component);
            if window.showing == Showing::Always {
                self.shown_while_starts_shown(&window.component);
            }
            if !window.logic {
                self.activities_outside_logic(window);
            }
            if window.showing == Showing::Hides {
                self.shown_while_reads_watched(&window.component, &followed);
                self.while_hidden(&window.component, &window.reached);
            }
            for each in &window.reached {
                if !every_component
                    .iter()
                    .any(|known| Rc::ptr_eq(known, &each.component))
                {
                    every_component.push(Rc::clone(&each.component));
                }
            }
        }
        for component in &every_component {
            for element in elements(component) {
                self.missing_activities(&element, &placed);
                self.queries_in_handlers(&element);
                self.assignments(&element);
                self.replaced_handlers(&element);
                self.animated_sizes(&element);
                if !(self.gpu && cost::TRANSFORM_NOT_DRAWN.software_renderer) {
                    self.undrawn_transforms(&element);
                }
                if !(self.gpu && cost::BACKDROP_BLUR_NOT_DRAWN.software_renderer) {
                    self.undrawn_backdrop_blur(&element);
                }
                self.long_for(&element);
                self.unknown_list_fields(&element);
                self.hidden_measure(&element);
            }
        }
        self.restarted_stopped_timers(&every_component);
    }

    /// The service global called `name`.
    fn global(&self, name: &str) -> Option<&'a GlobalDef> {
        self.globals
            .iter()
            .copied()
            .find(|global| global.name == name)
    }

    /// The activity `element` is an instance of, with whether it is placed only in `Logic`
    /// windows.
    fn activity_of(&self, element: &ElementRc) -> Option<(&'static str, bool)> {
        let ElementType::Component(base) = &element.borrow().base_type else {
            return None;
        };
        if !is_library(base) {
            return None;
        }
        let activity = self.tables.element(&base.id)?;
        Some((activity.name, activity.logic_only))
    }

    /// A read of what only an activity fills, while no window of the config places the
    /// activity's element: the property stays empty.
    fn missing_activities(&mut self, element: &ElementRc, placed: &BTreeSet<String>) {
        let mut reads = Vec::new();
        each_expression(element, |expression, at| {
            if let Expression::PropertyReference(target) = expression
                && let Some(global) = library_global(target)
            {
                reads.push((global, target.name().to_string(), at.clone()));
            }
        });
        for (global, name, at) in reads {
            let Some(definition) = self.global(&global) else {
                continue;
            };
            let Some(activity) = definition
                .properties
                .iter()
                .find(|property| property.name == name)
                .and_then(|property| property.activity)
            else {
                continue;
            };
            if placed.contains(activity) {
                continue;
            }
            let logic = self
                .tables
                .element(activity)
                .is_some_and(|element| element.logic_only);
            let place = if logic {
                format!("place `{activity} {{}}` in a `Logic` window")
            } else {
                format!("place `{activity} {{}}` in the window that shows it")
            };
            self.report(
                &at,
                demand::ACTIVITY_MISSING.name,
                format!("`{global}.{name}` stays empty: no window places `{activity}`"),
                Some(place),
            );
        }
    }

    /// A query called inside a handler, a `changed` handler or `init`: its answer arrives later,
    /// so the call gives the pending value, and the service hears nothing once the code has run.
    fn queries_in_handlers(&mut self, element: &ElementRc) {
        let mut asked = Vec::new();
        let mut look = |expression: &Expression, at: &SourceLocation| {
            expression.visit_recursive(&mut |inner| {
                if let Expression::FunctionCall {
                    function: Callable::Callback(target),
                    source_location,
                    ..
                } = inner
                    && let Some(global) = library_global(target)
                {
                    asked.push((
                        global,
                        target.name().to_string(),
                        source_location.clone().unwrap_or_else(|| at.clone()),
                    ));
                }
            });
        };
        each_handler(element, &mut look);
        for (global, name, at) in asked {
            let Some(definition) = self.global(&global) else {
                continue;
            };
            // an action's attempt answers from the table at once, so reading it is fine
            let Some(Declared::Query(query) | Declared::QueryAttempt(query)) =
                definition.callable(&name)
            else {
                continue;
            };
            self.report(
                &at,
                demand::QUERY_IN_HANDLER.name,
                format!(
                    "`{global}.{name}` is a query, whose answer arrives later: in a handler it \
                     gives the pending value, and the service hears nothing of it after the \
                     handler returns"
                ),
                Some(format!(
                    "read a query in a binding: bind `{global}.{}(…)` to a property and read the \
                     property in the handler",
                    query.name
                )),
            );
        }
    }

    /// A server or an agent (`#[activity(logic)]`) placed in a window that isn't a `Logic`: a
    /// hidden layer window counts nothing, so it acts only while the window is shown, and an
    /// `if` around it doesn't update while hidden.
    fn activities_outside_logic(&mut self, window: &Window) {
        for each in &window.reached {
            for element in elements(&each.component) {
                let Some((name, true)) = self.activity_of(&element) else {
                    continue;
                };
                self.report(
                    &element_location(&element),
                    demand::ACTIVITY_OUTSIDE_LOGIC.name,
                    format!(
                        "`{name}` acts only while window `{}` is shown: a server or an agent \
                         belongs in a `Logic` window",
                        window.component.id
                    ),
                    Some(format!(
                        "move `{name} {{}}` into a window that inherits `Logic`"
                    )),
                );
            }
        }
    }

    fn report(
        &mut self,
        at: &SourceLocation,
        rule: &'static str,
        message: String,
        help: Option<String>,
    ) {
        self.report_declared(at, None, rule, message, help);
    }

    /// [`report`](Self::report), and an allow at `declaration` silences it as well.
    fn report_declared(
        &mut self,
        at: &SourceLocation,
        declaration: Option<At>,
        rule: &'static str,
        message: String,
        help: Option<String>,
    ) {
        let at = self.places.at(at);
        self.found.push(Finding {
            rule,
            at,
            declaration,
            message,
            help: help.unwrap_or_default(),
        });
    }

    /// A timer or an endless animation that keeps running while the window is hidden.
    fn while_hidden(&mut self, window: &Rc<Component>, reached: &[Reached]) {
        for component in reached {
            for element in elements(&component.component) {
                if component.conditional || under_condition(&element) {
                    continue;
                }
                let at = element_location(&element);
                if is_timer(&element) && timer_runs_always(&element) && !stops_itself(&element) {
                    self.report(
                        &at,
                        cost::TIMER_WHILE_HIDDEN.name,
                        format!(
                            "this `Timer` runs while window `{}` is hidden, and wakes the shell \
                             each interval",
                            window.id
                        ),
                        Some("bind `running` to `Surface.shown`".to_owned()),
                    );
                }
                let mut endless = Vec::new();
                each_binding(&element, |binding, _, location| {
                    if let Some(PropertyAnimation::Static(animation)) = &binding.animation
                        && animation_is_endless(animation)
                    {
                        endless.push(location.clone());
                    }
                });
                for transition in &element.borrow().transitions {
                    for (_, location, animation) in &transition.property_animations {
                        if animation_is_endless(animation) {
                            endless.push(location.clone());
                        }
                    }
                }
                for location in endless {
                    self.report(
                        &location,
                        cost::TIMER_WHILE_HIDDEN.name,
                        format!(
                            "this animation never ends, and keeps the shell drawing while \
                             window `{}` is hidden",
                            window.id
                        ),
                        Some(
                            "bind `iteration-count` to `Surface.visible ? -1 : 1`, or start it \
                             from `Surface.visible`"
                                .to_owned(),
                        ),
                    );
                }
            }
        }
    }

    /// An assignment that removes a binding that depends on other properties.
    fn assignments(&mut self, element: &ElementRc) {
        let mut assigned = Vec::new();
        each_expression(element, |expression, at| {
            collect_assignments(expression, at, &mut assigned);
        });
        for (target, at) in assigned {
            let owner = target.element();
            let owner = owner.borrow();
            let is_callback = matches!(
                owner
                    .lookup_property(target.name(), PropertyLookupMode::InternalName)
                    .property_type,
                Type::Callback(_)
            );
            let Some(binding) = owner.binding(target.name()) else {
                continue;
            };
            if is_callback
                || !binding.two_way_bindings.is_empty()
                || !depends_on_properties(&binding.expression)
            {
                continue;
            }
            let bound = binding.span.as_ref().map_or_else(String::new, |span| {
                span.source_file
                    .as_ref()
                    .map(|file| {
                        format!(
                            " at line {}",
                            file.line_column(span.span.offset, ByteFormat::Utf8).0
                        )
                    })
                    .unwrap_or_default()
            });
            let declaration = binding.span.as_ref().and_then(|span| self.places.at(span));
            self.report_declared(
                &at,
                declaration,
                bindings::BOUND_ASSIGNED.name,
                format!(
                    "assigning `{}` removes its binding{bound}, which stops it following what it \
                     depends on",
                    target.name()
                ),
                Some(
                    "keep the changing value in a property of its own, or bind with `<=>`; a \
                     binding meant to hold only until the first assignment is fine: silence it \
                     with `// atria: allow(bound-assigned)` here or on the declaration"
                        .to_owned(),
                ),
            );
        }
    }

    /// `animate width` and `animate height` run the layout every frame, of an element in a layout
    /// or one that holds a layout; a plain rectangle outside any layout has none to run. The
    /// finding sits at the `animate` statement, where the author made the choice and an allow
    /// comment goes.
    fn animated_sizes(&mut self, element: &ElementRc) {
        if !reaches_layout(element) {
            return;
        }
        let mut animated = Vec::new();
        each_binding(element, |binding, name, at| {
            if matches!(name, "width" | "height")
                && matches!(binding.animation, Some(PropertyAnimation::Static(_)))
            {
                let statements = element
                    .borrow()
                    .debug
                    .iter()
                    .flat_map(|debug| debug.node.PropertyAnimation())
                    .collect::<Vec<_>>();
                animated.push((
                    name.to_owned(),
                    animate_statement(statements, name).unwrap_or_else(|| at.clone()),
                ));
            }
        });
        for transition in &element.borrow().transitions {
            for (target, at, _) in &transition.property_animations {
                let name = target.name();
                if matches!(name.as_str(), "width" | "height") {
                    let statements = transition.node.PropertyAnimation().collect();
                    animated.push((
                        name.to_string(),
                        animate_statement(statements, name).unwrap_or_else(|| at.clone()),
                    ));
                }
            }
        }
        let declaration = if animated.is_empty() {
            None
        } else {
            self.component_declaration(element)
        };
        for (name, at) in animated {
            self.report_declared(
                &at,
                declaration,
                cost::SIZE_ANIMATED.name,
                format!("animating `{name}` runs the layout again every frame"),
                Some("animate `x`, `y`, `opacity` or a scale instead".to_owned()),
            );
        }
    }

    /// The `component` keyword of the declaration `element` is written in: a comment there
    /// silences a rule for everything inside the component.
    fn component_declaration(&mut self, element: &ElementRc) -> Option<At> {
        let borrowed = element.borrow();
        let debug = borrowed.debug.first()?;
        let mut node = Some((*debug.node).clone());
        while let Some(each) = node {
            if each.kind() == SyntaxKind::Component {
                // the keyword's line: the node's own start may include the comments before it
                let start = each.child_token(SyntaxKind::Identifier).map_or_else(
                    || each.text_range().start(),
                    |keyword| keyword.text_range().start(),
                );
                return self.places.at_offset(&each.source_file, usize::from(start));
            }
            node = each.parent();
        }
        None
    }

    /// A binding of `transform-rotation` or `transform-scale`, which the software renderer
    /// leaves out.
    fn undrawn_transforms(&mut self, element: &ElementRc) {
        let mut bound = Vec::new();
        each_binding(element, |_, name, at| {
            if matches!(
                name,
                "transform-rotation"
                    | "transform-scale"
                    | "transform-scale-x"
                    | "transform-scale-y"
            ) {
                bound.push((name.to_owned(), at.clone()));
            }
        });
        for (name, at) in bound {
            self.report(
                &at,
                cost::TRANSFORM_NOT_DRAWN.name,
                format!(
                    "`{name}` is not drawn by the software renderer this check assumes (`--renderer` is not `gpu`): the element draws untransformed. With `--renderer gpu` (`ATRIA_RENDERER=gpu`) it draws, and the check skips this lint"
                ),
                Some(
                    "animate the size, the position or the opacity instead, or draw the shape with a `Path`"
                        .to_owned(),
                ),
            );
        }
    }

    /// A binding of `backdrop-blur`, which the software renderer leaves out.
    fn undrawn_backdrop_blur(&mut self, element: &ElementRc) {
        let mut bound = Vec::new();
        each_binding(element, |_, name, at| {
            if name == "backdrop-blur" {
                bound.push(at.clone());
            }
        });
        for at in bound {
            self.report(
                &at,
                cost::BACKDROP_BLUR_NOT_DRAWN.name,
                "`backdrop-blur` is not drawn by the software renderer this check assumes (`--renderer` is not `gpu`): the rectangle draws without the blur. With `--renderer gpu` (`ATRIA_RENDERER=gpu`) it blurs only what its own window drew under it, and the check skips this lint".to_owned(),
                Some(
                    "draw a translucent `background` without the blur, or check with `--renderer gpu` (`ATRIA_RENDERER=gpu`) and allow the lint where the blur is meant"
                        .to_owned(),
                ),
            );
        }
    }

    /// An element that is invisible for good (`opacity: 0` or `visible: false`, constant) and
    /// has no `x` or `y`, in a parent that is no layout: the compiler merges its layout info
    /// into the parent's, so it holds the parent at least as large as itself.
    fn hidden_measure(&mut self, element: &ElementRc) {
        let Some(parent) = i_slint_compiler::object_tree::find_parent_element(element) else {
            return;
        };
        if is_layout(&parent) {
            return;
        }
        let invisible = {
            let element = element.borrow();
            if element.binding("x").is_some() || element.binding("y").is_some() {
                return;
            }
            let constant = |name: &str, value: fn(&Expression) -> bool| {
                element.binding(name).is_some_and(|binding| {
                    binding.two_way_bindings.is_empty() && value(&binding.expression)
                })
            };
            constant("opacity", is_zero) || constant("visible", is_false)
        };
        if invisible {
            self.report(
                &element_location(element),
                cost::MEASURE_WHILE_HIDDEN.name,
                "the element holds its parent at least as large as itself although it is invisible"
                    .to_owned(),
                Some("give it `x: 0;` if it only measures; delete it otherwise".to_owned()),
            );
        }
    }

    /// A `reveal-edge` on a window whose anchors give it no edge: anchored to none, to two
    /// opposite sides only, or to a corner. Silent where `anchors` isn't a literal.
    fn reveal_edge(&mut self, window: &Rc<Component>) {
        let mut reveal = None;
        let mut anchors = None;
        let mut element = Rc::clone(&window.root_element);
        loop {
            let next = {
                let borrowed = element.borrow();
                if reveal.is_none()
                    && let Some(binding) = borrowed.binding("reveal-edge")
                {
                    reveal = Some((
                        is_zero(&binding.expression),
                        binding
                            .span
                            .clone()
                            .unwrap_or_else(|| element_location(&element)),
                    ));
                }
                if anchors.is_none()
                    && let Some(binding) = borrowed.binding("anchors")
                {
                    anchors = Some(literal_anchors(&binding.expression));
                }
                match &borrowed.base_type {
                    ElementType::Component(base) => Rc::clone(&base.root_element),
                    _ => break,
                }
            };
            element = next;
        }
        let Some((false, at)) = reveal else {
            return;
        };
        // not bound: every side false
        let sides = anchors.unwrap_or(Some([false; 4]));
        let Some([top, bottom, left, right]) = sides else {
            return;
        };
        let anchor = atria_wayland::Anchor {
            top,
            bottom,
            left,
            right,
        };
        if anchor.edge().is_none() {
            self.report(
                &at,
                windows::REVEAL_EDGE_WITHOUT_EDGE.name,
                "`reveal-edge` does nothing: the window's anchors give it no edge".to_owned(),
                Some(
                    "anchor the window to one side (`bottom: true`, with `left` and `right` to stretch along it), not to none, two opposite sides only, or a corner"
                        .to_owned(),
                ),
            );
        }
    }

    /// A `LockWindow` whose `background` is a constant with alpha below 1.
    fn lock_transparent(&mut self, window: &Rc<Component>) {
        let mut background = None;
        let mut is_lock = false;
        let mut element = Rc::clone(&window.root_element);
        loop {
            let next = {
                let borrowed = element.borrow();
                if background.is_none()
                    && let Some(binding) = borrowed.binding("background")
                {
                    background = Some((
                        is_translucent(&binding.expression),
                        binding
                            .span
                            .clone()
                            .unwrap_or_else(|| element_location(&element)),
                    ));
                }
                match &borrowed.base_type {
                    ElementType::Component(base) => {
                        is_lock |= base.id == "LockWindow" && is_library(base);
                        Rc::clone(&base.root_element)
                    }
                    _ => break,
                }
            };
            element = next;
        }
        let Some((true, at)) = background else {
            return;
        };
        if is_lock {
            self.report(
                &at,
                windows::LOCK_TRANSPARENT.name,
                "this lock window's `background` is not opaque, and the compositor shows only its own colour behind a lock".to_owned(),
                Some("use an opaque `background`; a lock window has no desktop to show through".to_owned()),
            );
        }
    }

    /// A handler written on a library element for a callback that the element's own behaviour
    /// sets: it replaces that behaviour.
    fn replaced_handlers(&mut self, element: &ElementRc) {
        for replaced in REPLACED {
            let at = element.borrow().binding(replaced.handler).map(|binding| {
                binding
                    .span
                    .clone()
                    .unwrap_or_else(|| element_location(element))
            });
            if let Some(at) = at
                && inherits_library(element, replaced.component)
            {
                self.report(
                    &at,
                    replaced.rule,
                    format!(
                        "this `{}` handler replaces the one of `{}`, which {}",
                        replaced.handler, replaced.component, replaced.loses
                    ),
                    Some(replaced.help.to_owned()),
                );
            }
        }
    }

    /// A callback a window declares that is spelled almost like an event of a global (`<global>-…`,
    /// the prefix of its events) but is none of them, or is one of them with other arguments: no
    /// service calls it, and `atria msg call` doesn't reach the events either.
    fn events(&mut self, window: &Rc<Component>) {
        let events: Vec<(String, &'static str, Vec<String>)> = self
            .globals
            .iter()
            .flat_map(|global| &global.events)
            .map(|event| {
                let arguments = event
                    .arguments
                    .iter()
                    .map(|argument| format!("{}: {}", argument.name, argument.slint_type))
                    .collect();
                (event.callback.clone(), event.global, arguments)
            })
            .collect();
        let prefixes: Vec<(String, &'static str)> = self
            .globals
            .iter()
            .filter(|global| !global.events.is_empty())
            .map(|global| (global.event_prefix(), global.name))
            .collect();
        let mut found = Vec::new();
        let mut component = Rc::clone(window);
        loop {
            if !is_library(&component) {
                let element = component.root_element.borrow();
                for (name, declaration) in &element.property_declarations {
                    let Type::Callback(signature) = &declaration.property_type else {
                        continue;
                    };
                    if declaration.visibility == PropertyVisibility::Private {
                        continue;
                    }
                    let Some((prefix, global)) = prefixes
                        .iter()
                        .find(|(prefix, _)| name.starts_with(prefix.as_str()))
                    else {
                        continue;
                    };
                    let Some(at) = declaration.node.as_ref().map(Spanned::to_source_location)
                    else {
                        continue;
                    };
                    let declared: Vec<String> =
                        signature.args.iter().map(ToString::to_string).collect();
                    found.push((name.to_string(), declared, at, prefix.clone(), *global));
                }
            }
            let next = match &component.root_element.borrow().base_type {
                ElementType::Component(base) => Rc::clone(base),
                _ => break,
            };
            component = next;
        }
        for (name, declared, at, prefix, global) in found {
            self.event_callback(&name, &declared, &at, (&prefix, global), &events);
        }
    }

    /// The finding for the callback `name` that takes `declared`, named with `prefix`, the prefix
    /// of `global`'s events: none when it is one of `events` and takes its arguments.
    fn event_callback(
        &mut self,
        name: &str,
        declared: &[String],
        at: &SourceLocation,
        (prefix, global): (&str, &str),
        events: &[(String, &'static str, Vec<String>)],
    ) {
        if let Some((_, _, arguments)) = events.iter().find(|(callback, _, _)| callback == name) {
            let types: Vec<&str> = arguments
                .iter()
                .filter_map(|argument| argument.split_once(": ").map(|(_, ty)| ty))
                .collect();
            if declared == types {
                return;
            }
            self.report(
                at,
                events::EVENT_SIGNATURE.name,
                format!(
                    "`{name}` is an event of `{global}`, but takes ({}) where the event passes \
                     ({}): the event isn't delivered to it",
                    declared.join(", "),
                    types.join(", ")
                ),
                Some(format!(
                    "declare it as `callback {name}({});`",
                    arguments.join(", ")
                )),
            );
            return;
        }
        let known: Vec<&str> = events
            .iter()
            .filter(|(callback, _, _)| callback.starts_with(prefix))
            .map(|(callback, _, _)| callback.as_str())
            .collect();
        // a name that only starts like the global's is the config's own
        let Some(nearest) = nearest(name, &known) else {
            return;
        };
        self.report(
            at,
            events::EVENT_UNKNOWN.name,
            format!(
                "`{name}` is spelled like an event of `{global}` but is none of its events, so no \
                 service calls it"
            ),
            Some(format!(
                "did you mean `{nearest}`? A callback of the config's own needs a name further \
                 from the events of `{global}`"
            )),
        );
    }

    /// A `shown-while` bound by a window that starts shown, in its own body, through a two-way
    /// binding, or in a base the config declares.
    fn shown_while_starts_shown(&mut self, window: &Rc<Component>) {
        let mut element = Rc::clone(&window.root_element);
        loop {
            let next = {
                let borrowed = element.borrow();
                if let Some(binding) = borrowed.binding("shown-while") {
                    let at = binding
                        .span
                        .clone()
                        .unwrap_or_else(|| borrowed.to_source_location());
                    self.report(
                        &at,
                        windows::SHOWN_WHILE_STARTS_SHOWN.name,
                        format!(
                            "`shown-while` does nothing on window `{}`, which starts shown: the runtime follows it only for a window that starts hidden",
                            window.id
                        ),
                        Some("add `starts-hidden: true;` to the window".to_owned()),
                    );
                    return;
                }
                match &borrowed.base_type {
                    ElementType::Component(base) => Rc::clone(&base.root_element),
                    _ => return,
                }
            };
            element = next;
        }
    }

    /// The watched or rate-driven properties a `Logic` window reads, which stay followed while
    /// every other window is hidden.
    fn read_by_logic(&self, windows: &[Window]) -> Vec<(&'a str, PropertyId)> {
        let mut followed = Vec::new();
        for each in windows.iter().filter(|window| window.logic) {
            for reached in &each.reached {
                for element in elements(&reached.component) {
                    each_expression(&element, |expression, _| {
                        if let Some(read) = self.read_of(expression) {
                            followed.push((read.0.name, read.2));
                        }
                    });
                }
            }
        }
        followed
    }

    /// The watched or rate-driven property `expression` reads, or asks at a rate: its global, its
    /// name and its id.
    fn read_of(&self, expression: &Expression) -> Option<(&'a GlobalDef, String, PropertyId)> {
        let target = reference(expression)?;
        let global = self.global(&library_global(target)?)?;
        let name = target.name().to_string();
        let id = global
            .properties
            .iter()
            .find(|property| property.name == name)
            .and_then(|property| property.read)
            .map(|read| read.property)
            .or_else(|| {
                let ask = global.rates.iter().find(|ask| ask.name == name)?;
                Some(ask.property)
            })?;
        Some((global, name, id))
    }

    /// A `shown-while` of a window that starts hidden, reading a watched or rate-driven property
    /// that no `Logic` window reads: the hidden window doesn't count, so the property is not
    /// kept current and the condition cannot change.
    fn shown_while_reads_watched(
        &mut self,
        window: &Rc<Component>,
        followed: &[(&'a str, PropertyId)],
    ) {
        let (at, reads) = {
            let element = window.root_element.borrow();
            let Some(binding) = element.binding("shown-while") else {
                return;
            };
            let at = binding
                .span
                .clone()
                .unwrap_or_else(|| element.to_source_location());
            let mut reads = Vec::new();
            binding.expression.visit_recursive(&mut |inner| {
                if let Some((global, name, id)) = self.read_of(inner)
                    && !followed.contains(&(global.name, id))
                {
                    reads.push(format!("{}.{name}", global.name));
                }
            });
            (at, reads)
        };
        for read in reads {
            self.report(
                &at,
                windows::SHOWN_WHILE_READS_WATCHED.name,
                format!(
                    "`shown-while` of window `{}` reads `{read}`, which no counting window keeps current while it is hidden: the condition cannot change",
                    window.id
                ),
                Some(format!(
                    "read `{read}` in a `Logic` window, or in a window that is shown"
                )),
            );
        }
    }

    /// A rate ask, `<property>-every(interval)`, that another read of the property in the same
    /// window asks a shorter interval of, in its scope or one around it: the window follows the
    /// shortest interval asked, so the ask changes nothing.
    fn rate_overridden(&mut self, window: &Rc<Component>) {
        let mut walk = RateWalk {
            linter: self,
            scopes: vec![0],
            reads: Vec::new(),
        };
        walk.element(&window.root_element, 0);
        let reads = walk.reads;
        let scopes = walk.scopes;
        let encloses = |outer: usize, inner: usize| {
            let mut scope = inner;
            loop {
                if scope == outer {
                    return true;
                }
                match scopes.get(scope) {
                    Some(&parent) if parent != scope => scope = parent,
                    _ => return false,
                }
            }
        };
        for ask in reads.iter().filter(|read| read.ask) {
            let shorter = reads
                .iter()
                .filter(|read| {
                    read.global == ask.global
                        && read.property == ask.property
                        && read.interval < ask.interval
                        && encloses(read.scope, ask.scope)
                })
                .min_by_key(|read| read.interval);
            let Some(shorter) = shorter else {
                continue;
            };
            let (line, _) = shorter.at.source_file.as_ref().map_or((0, 0), |file| {
                file.line_column(shorter.at.span.offset, ByteFormat::Utf8)
            });
            let file = shorter
                .at
                .source_file
                .as_ref()
                .and_then(|file| file.path().as_native_path())
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.report(
                &ask.at,
                cost::RATE_OVERRIDDEN.name,
                format!(
                    "{} has no effect: `{}` at {file}:{line} asks every {} in the same window, and the shortest interval wins",
                    ask.name,
                    shorter.name,
                    compact(shorter.interval, " "),
                ),
                Some(
                    "ask the same interval everywhere, or move the faster read under the `if` that needs it"
                        .to_owned(),
                ),
            );
        }
    }

    /// A `for` over a list that can grow long, outside a `ListView`.
    fn long_for(&mut self, element: &ElementRc) {
        let model = {
            let element = element.borrow();
            let Some(repeated) = &element.repeated else {
                return;
            };
            if repeated.is_conditional_element || repeated.is_listview.is_some() {
                return;
            }
            repeated.model.clone()
        };
        let mut long = Vec::new();
        model.visit_recursive(&mut |expression| {
            if let Some(target) = reference(expression)
                && let Some(global) = library_global(target)
                && self.global(&global).is_some_and(|definition| {
                    definition
                        .properties
                        .iter()
                        .any(|property| property.long && property.name == target.name().as_str())
                })
            {
                long.push(format!("{global}.{}", target.name()));
            }
        });
        let at = element_location(element);
        for list in long {
            self.report(
                &at,
                cost::FOR_LONG.name,
                format!("`for` builds a row for every entry of `{list}`, shown or not"),
                Some("show it in a `ListView`, which builds only the visible rows".to_owned()),
            );
        }
    }

    /// A literal field name of a `Lists` callback's conditions or `field` argument that the row
    /// type doesn't have: it would match nothing. A name built at run time is skipped.
    fn unknown_list_fields(&mut self, element: &ElementRc) {
        let mut found: Vec<(SourceLocation, String, String, Vec<String>)> = Vec::new();
        each_expression(element, |expression, binding_at| {
            let Expression::FunctionCall {
                function: Callable::Callback(target),
                arguments,
                source_location,
            } = expression
            else {
                return;
            };
            if library_global(target).as_deref() != Some("Lists") {
                return;
            }
            let Type::Callback(signature) = target.ty() else {
                return;
            };
            let Some(Type::Array(row)) = signature.args.first() else {
                return;
            };
            let Type::Struct(row) = &**row else {
                return;
            };
            let StructName::User { name: row_name, .. } = &row.name else {
                return;
            };
            let fields: Vec<String> = row.fields.keys().map(ToString::to_string).collect();
            let mut named: Vec<String> = Vec::new();
            for (argument, name) in arguments.iter().zip(&signature.arg_names) {
                match name.as_str() {
                    "field" => named.extend(string_literal(argument)),
                    "conditions" => argument.visit_recursive(&mut |inner| {
                        named.extend(condition_field(inner));
                    }),
                    _ => {}
                }
            }
            for field in named {
                if !fields.contains(&field.replace('_', "-")) {
                    found.push((
                        source_location
                            .clone()
                            .unwrap_or_else(|| binding_at.clone()),
                        field,
                        row_name.to_string(),
                        fields.clone(),
                    ));
                }
            }
        });
        for (at, field, row, fields) in found {
            self.report(
                &at,
                bindings::LIST_FIELD_UNKNOWN.name,
                format!("`{field}` is not a field of `{row}`, so this matches nothing"),
                Some(format!("the fields are {}", fields.join(", "))),
            );
        }
    }

    /// `restart()` on a timer that nothing starts: Slint's `restart` does nothing on a timer that
    /// isn't running, so one that begins stopped and is never started stays stopped.
    fn restarted_stopped_timers(&mut self, components: &[Rc<Component>]) {
        let mut uses: BTreeMap<(SourcePath, usize), TimerUse> = BTreeMap::new();
        for component in components {
            for element in elements(component) {
                each_expression(&element, |expression, at| {
                    let Some((timer, call)) = timer_call(expression) else {
                        return;
                    };
                    let Some(key) = element_key(&timer) else {
                        return;
                    };
                    let timer_use = uses.entry(key).or_insert_with(|| TimerUse {
                        timer,
                        restarts: Vec::new(),
                        starts: false,
                        stops: false,
                    });
                    match call {
                        TimerCall::Start => timer_use.starts = true,
                        TimerCall::Stop => timer_use.stops = true,
                        TimerCall::Restart(place) => {
                            timer_use.restarts.push(place.unwrap_or_else(|| at.clone()));
                        }
                    }
                });
            }
        }
        for timer_use in uses.into_values() {
            if timer_use.starts || !timer_starts_stopped(&timer_use.timer, timer_use.stops) {
                continue;
            }
            for at in timer_use.restarts {
                self.report(
                    &at,
                    cost::TIMER_RESTARTED_WHILE_STOPPED.name,
                    "`restart()` does nothing on a timer that isn't running, and nothing starts \
                     this one"
                        .to_owned(),
                    Some("`if t.running { t.restart(); } else { t.start(); }`".to_owned()),
                );
            }
        }
    }
}

/// How the config uses one `Timer`: where it restarts it, and whether anything starts it.
struct TimerUse {
    timer: ElementRc,
    restarts: Vec<SourceLocation>,
    starts: bool,
    stops: bool,
}

/// What an expression does to a timer: the timer and whether it starts, stops or restarts it.
enum TimerCall {
    Start,
    Stop,
    /// With the place of the call, when the compiler kept it.
    Restart(Option<SourceLocation>),
}

/// The timer `expression` starts, stops, restarts or assigns `running`, and how. An assignment of
/// anything but `false` counts as a start.
fn timer_call(expression: &Expression) -> Option<(ElementRc, TimerCall)> {
    match expression {
        Expression::FunctionCall {
            function: Callable::Builtin(function),
            arguments,
            source_location,
        } => {
            let call = match function {
                BuiltinFunction::StartTimer => TimerCall::Start,
                BuiltinFunction::StopTimer => TimerCall::Stop,
                BuiltinFunction::RestartTimer => TimerCall::Restart(source_location.clone()),
                _ => return None,
            };
            match arguments.first() {
                Some(Expression::ElementReference(timer)) => Some((timer.upgrade()?, call)),
                _ => None,
            }
        }
        Expression::SelfAssignment { lhs, rhs, .. } => {
            let Expression::PropertyReference(target) = &**lhs else {
                return None;
            };
            if target.name() != "running" || !is_timer(&target.element()) {
                return None;
            }
            let call = if matches!(**rhs, Expression::BoolLiteral(false)) {
                TimerCall::Stop
            } else {
                TimerCall::Start
            };
            Some((target.element(), call))
        }
        _ => None,
    }
}

/// Where the element is written, which names it across the lowered copies Slint makes of a timer
/// (the one its calls point to and the one its assignments point to are two elements).
fn element_key(element: &ElementRc) -> Option<(SourcePath, usize)> {
    let at = element.borrow().debug.first()?.node.to_source_location();
    Some((at.source_file?.path().to_owned(), at.span.offset))
}

/// Whether the timer's `running` is the constant `false` in the config's source, or not written
/// there and so true until stopped. The lowered timer has no bindings left to read.
fn timer_starts_stopped(timer: &ElementRc, stops: bool) -> bool {
    let element = timer.borrow();
    let Some(debug) = element.debug.first() else {
        return false;
    };
    let written = debug.node.Binding().find_map(|binding| {
        (binding.child_token(SyntaxKind::Identifier)?.text() == "running")
            .then(|| binding.BindingExpression().text().to_string())
    });
    if let Some(value) = written {
        return value.trim().trim_end_matches(';').trim() == "false";
    }
    let two_way = debug.node.TwoWayBinding().any(|binding| {
        binding
            .child_token(SyntaxKind::Identifier)
            .is_some_and(|name| name.text() == "running")
    });
    !two_way && stops
}

/// The components `window` reaches: itself, those its elements are of, and the globals its
/// expressions name, each with whether some use of it sits under a condition.
fn reach(window: &Rc<Component>) -> Vec<Reached> {
    let mut reached: Vec<Reached> = Vec::new();
    let mut pending = vec![(Rc::clone(window), false)];
    while let Some((component, conditional)) = pending.pop() {
        if reached.iter().any(|known| {
            Rc::ptr_eq(&known.component, &component) && known.conditional == conditional
        }) {
            continue;
        }
        for element in elements(&component) {
            let element_conditional = conditional || under_condition(&element);
            if let ElementType::Component(base) = &element.borrow().base_type {
                pending.push((Rc::clone(base), element_conditional));
            }
            each_expression(&element, |expression, _| {
                if let Some(target) = reference(expression)
                    && let Some(owner) = target.element().borrow().enclosing_component.upgrade()
                    && owner.is_global()
                {
                    pending.push((owner, false));
                }
            });
        }
        reached.push(Reached {
            component,
            conditional,
        });
    }
    reached
}

/// Every element of `component`, its root first, not those of the components it uses.
fn elements(component: &Component) -> Vec<ElementRc> {
    let mut all = Vec::new();
    let mut pending = vec![Rc::clone(&component.root_element)];
    while let Some(element) = pending.pop() {
        pending.extend(element.borrow().children.iter().rev().map(Rc::clone));
        all.push(element);
    }
    all
}

/// Whether `element` is a layout, or inherits one.
fn is_layout(element: &ElementRc) -> bool {
    match &element.borrow().base_type {
        ElementType::Builtin(builtin) => matches!(
            builtin.name.as_str(),
            "HorizontalLayout" | "VerticalLayout" | "GridLayout"
        ),
        ElementType::Component(base) => is_layout(&base.root_element),
        _ => false,
    }
}

/// Whether `element` is a layout or holds one, in its children or in the components they are of.
fn holds_layout(element: &ElementRc) -> bool {
    is_layout(element)
        || element.borrow().children.iter().any(|child| {
            holds_layout(child)
                || matches!(
                    &child.borrow().base_type,
                    ElementType::Component(base) if elements(base).iter().any(is_layout)
                )
        })
}

/// Whether a change of `element`'s size reaches a layout: it sits in one, or it is or holds one.
fn reaches_layout(element: &ElementRc) -> bool {
    i_slint_compiler::object_tree::find_parent_element(element)
        .is_some_and(|parent| is_layout(&parent))
        || holds_layout(element)
}

/// Whether `element` is inside an `if` or a `for` of its component, which decides whether it
/// exists.
fn under_condition(element: &ElementRc) -> bool {
    let mut current = Some(Rc::clone(element));
    while let Some(each) = current {
        if each
            .borrow()
            .repeated
            .as_ref()
            .is_some_and(|repeated| repeated.is_conditional_element)
        {
            return true;
        }
        current = i_slint_compiler::object_tree::find_parent_element(&each);
    }
    false
}

/// Calls `visit` with each binding of `element`: the binding, its property's name, and where it
/// stands (the element's, where the binding has no place).
fn each_binding(
    element: &ElementRc,
    mut visit: impl FnMut(&BindingExpression, &str, &SourceLocation),
) {
    let element_at = element_location(element);
    let element = element.borrow();
    for (name, binding) in element.bindings_including_synthetic() {
        let binding = binding.borrow();
        let at = binding.span.clone().unwrap_or_else(|| element_at.clone());
        visit(&binding, name, &at);
    }
}

fn element_location(element: &ElementRc) -> SourceLocation {
    element.borrow().to_source_location()
}

/// Calls `visit` with every expression of `element`, and each one inside those, with the place
/// of the binding it is in (the element's, where there is none): its bindings, handlers and
/// functions, the model of its `for`, its `changed` handlers and states, and, on a component's
/// root, its `init` code.
fn each_expression(handle: &ElementRc, mut visit: impl FnMut(&Expression, &SourceLocation)) {
    each_expression_except_model(handle, &mut visit);
    if let Some(repeated) = &handle.borrow().repeated {
        repeated
            .model
            .visit_recursive(&mut |inner| visit(inner, &element_location(handle)));
    }
}

/// Calls `visit` with the expressions of `element` that a property can depend on: its bindings
/// and functions and its states, not callback handlers, `changed` handlers or `init` code, which
/// run once and make no read the services hear of. The model of an `if` or a `for` is left out.
fn each_dependency_expression(
    element: &ElementRc,
    mut visit: impl FnMut(&Expression, &SourceLocation),
) {
    each_binding(element, |binding, name, at| {
        let is_handler = matches!(
            element
                .borrow()
                .lookup_property(name, PropertyLookupMode::InternalName)
                .property_type,
            Type::Callback(_)
        );
        if !is_handler {
            binding
                .expression
                .visit_recursive(&mut |inner| visit(inner, at));
        }
    });
    let at = element_location(element);
    for state in &element.borrow().states {
        let conditions = state.condition.iter();
        let changes = state
            .property_changes
            .iter()
            .map(|(_, expression, _)| expression);
        for expression in conditions.chain(changes) {
            expression.visit_recursive(&mut |inner| visit(inner, &at));
        }
    }
}

/// [`each_expression`] without the model of the element's `if` or `for`, which is read where the
/// element is, not inside it.
fn each_expression_except_model(
    handle: &ElementRc,
    mut visit: impl FnMut(&Expression, &SourceLocation),
) {
    let element = handle;
    let mut each = |expression: &Expression, at: &SourceLocation| {
        expression.visit_recursive(&mut |inner| visit(inner, at));
    };
    each_binding(element, |binding, _, at| each(&binding.expression, at));
    let at = element_location(element);
    let element = element.borrow();
    for expressions in element.change_callbacks.values() {
        for expression in expressions.borrow().iter() {
            each(expression, &at);
        }
    }
    for state in &element.states {
        if let Some(condition) = &state.condition {
            each(condition, &at);
        }
        for (_, expression, _) in &state.property_changes {
            each(expression, &at);
        }
    }
    if let Some(component) = element.enclosing_component.upgrade()
        && Rc::ptr_eq(&component.root_element, handle)
    {
        for expression in component.init_code.borrow().iter() {
            each(expression, &at);
        }
    }
}

/// Calls `visit` with the code of `element` that runs once when something happens, with the place
/// of the handler it is in (the element's, where there is none): its callback handlers, its
/// `changed` handlers, and, on a component's root, its `init` code. A binding, a function and
/// a state are left out.
fn each_handler(handle: &ElementRc, visit: &mut dyn FnMut(&Expression, &SourceLocation)) {
    let element = handle;
    let mut handlers = Vec::new();
    each_binding(element, |binding, name, at| {
        let is_handler = matches!(
            element
                .borrow()
                .lookup_property(name, PropertyLookupMode::InternalName)
                .property_type,
            Type::Callback(_)
        );
        if is_handler {
            handlers.push((binding.expression.clone(), at.clone()));
        }
    });
    for (expression, at) in &handlers {
        visit(expression, at);
    }
    let at = element_location(element);
    let element = element.borrow();
    for expressions in element.change_callbacks.values() {
        for expression in expressions.borrow().iter() {
            visit(expression, &at);
        }
    }
    if let Some(component) = element.enclosing_component.upgrade()
        && Rc::ptr_eq(&component.root_element, handle)
    {
        for expression in component.init_code.borrow().iter() {
            visit(expression, &at);
        }
    }
}

/// The text of a string literal, through the casts the compiler puts around it.
fn string_literal(expression: &Expression) -> Option<String> {
    match expression {
        Expression::StringLiteral(text) => Some(text.to_string()),
        Expression::Cast { from, .. } => string_literal(from),
        _ => None,
    }
}

/// The literal field a condition names: the first argument of `Lists.equals(…)` and its
/// siblings, or the `field` of a `ListCondition` written out.
fn condition_field(expression: &Expression) -> Option<String> {
    match expression {
        Expression::FunctionCall {
            function: Callable::Function(target),
            arguments,
            ..
        } if library_global(target).as_deref() == Some("Lists") => {
            let Type::Function(signature) = target.ty() else {
                return None;
            };
            (signature
                .arg_names
                .first()
                .is_some_and(|name| name == "field"))
            .then(|| string_literal(arguments.first()?))
            .flatten()
        }
        Expression::Struct { values, .. } => string_literal(values.get("field")?),
        _ => None,
    }
}

/// A read of a rate-driven property: bare, which asks the property's default interval, or a
/// `-every` ask.
struct RateRead<'a> {
    global: &'a str,
    property: PropertyId,
    /// `System.memory` for a bare read, `System.memory-every(3s)` for an ask.
    name: String,
    ask: bool,
    interval: Duration,
    scope: usize,
    at: SourceLocation,
}

/// The reads of rate-driven properties in a window, with the `if` or `for` each is in: `scopes`
/// holds each scope's parent, the window being scope 0.
struct RateWalk<'l, 'a> {
    linter: &'l Linter<'a>,
    scopes: Vec<usize>,
    reads: Vec<RateRead<'a>>,
}

impl RateWalk<'_, '_> {
    /// `element` and what it holds, and the components it is of, in `scope`.
    fn element(&mut self, element: &ElementRc, scope: usize) {
        let mut inner = scope;
        if element.borrow().repeated.is_some() {
            inner = self.scopes.len();
            self.scopes.push(scope);
            let model = element
                .borrow()
                .repeated
                .as_ref()
                .map(|repeated| repeated.model.clone());
            if let Some(model) = model {
                let at = element_location(element);
                model.visit_recursive(&mut |expression| self.read(expression, scope, &at));
            }
        }
        each_dependency_expression(element, |expression, at| self.read(expression, inner, at));
        let children = element.borrow().children.clone();
        for child in &children {
            self.element(child, inner);
        }
        let base = match &element.borrow().base_type {
            ElementType::Component(base) => Some(Rc::clone(&base.root_element)),
            _ => None,
        };
        if let Some(base) = base {
            self.element(&base, inner);
        }
    }

    fn read(&mut self, expression: &Expression, scope: usize, at: &SourceLocation) {
        let Some((global, name, id)) = self.linter.read_of(expression) else {
            return;
        };
        // a `has-…` beside an ask asks nothing of its own
        let presence = global
            .properties
            .iter()
            .enumerate()
            .any(|(index, property)| {
                property.name == name
                    && property
                        .read
                        .is_some_and(|read| read.property.index != index)
            });
        if presence {
            return;
        }
        let ask = global.rates.iter().any(|ask| ask.name == name);
        let interval = if ask {
            let Expression::FunctionCall { arguments, .. } = expression else {
                return;
            };
            let Some(interval) = arguments.first().and_then(duration_literal) else {
                return;
            };
            if interval.is_zero() {
                return;
            }
            interval.max(RateAskDef::FLOOR)
        } else {
            let Some(rate) = global.rates.iter().find(|rate| rate.property == id) else {
                return;
            };
            rate.default
        };
        let label = if ask {
            format!("{}.{name}({})", global.name, compact(interval, ""))
        } else {
            format!("{}.{name}", global.name)
        };
        self.reads.push(RateRead {
            global: global.name,
            property: id,
            name: label,
            ask,
            interval,
            scope,
            at: at.clone(),
        });
    }
}

/// The value of a constant duration, through the casts the compiler puts around it.
fn duration_literal(expression: &Expression) -> Option<Duration> {
    match expression {
        Expression::NumberLiteral(millis, Unit::Ms) => {
            Duration::try_from_secs_f64(*millis / 1000.0).ok()
        }
        Expression::Cast { from, .. } => duration_literal(from),
        _ => None,
    }
}

/// `3s` or `500ms` as a config writes it, `3 s` or `500 ms` with a `gap`.
fn compact(interval: Duration, gap: &str) -> String {
    if interval.subsec_millis() == 0 {
        format!("{}{gap}s", interval.as_secs())
    } else {
        format!("{}{gap}ms", interval.as_millis())
    }
}

/// The property or callback an expression reads or calls.
fn reference(expression: &Expression) -> Option<&NamedReference> {
    match expression {
        Expression::PropertyReference(target)
        | Expression::FunctionCall {
            function: Callable::Callback(target) | Callable::Function(target),
            ..
        } => Some(target),
        _ => None,
    }
}

/// A callback of a library element that the element sets itself.
struct Replaced {
    component: &'static str,
    handler: &'static str,
    rule: &'static str,
    /// What a handler of the config takes away.
    loses: &'static str,
    help: &'static str,
}

const REPLACED: &[Replaced] = &[
    Replaced {
        component: "SecretField",
        handler: "accepted",
        rule: library_elements::SECRET_FIELD_HANDLER_REPLACED.name,
        loses: "calls `submitted` and clears the text: the secret stays in the field",
        help: "handle `submitted(secret)` for Return, and `field.clear()` after sending by a button",
    },
    Replaced {
        component: "SecretField",
        handler: "edited",
        rule: library_elements::SECRET_FIELD_HANDLER_REPLACED.name,
        loses: "calls `typed` and restarts `clear-after`: the text is never cleared by time",
        help: "handle `typed()` for an edit",
    },
    Replaced {
        component: "ClickArea",
        handler: "pointer-event",
        rule: library_elements::CLICK_AREA_HANDLER_REPLACED.name,
        loses: "calls `clicked-with`, `pressed-with`, `released-with`, `held` and `clicked`",
        help: "use `clicked-with`, `pressed-with`, `released-with` and `held`, or a `TouchArea` to handle `pointer-event` yourself",
    },
    Replaced {
        component: "ClickArea",
        handler: "scroll-event",
        rule: library_elements::CLICK_AREA_HANDLER_REPLACED.name,
        loses: "calls `stepped`",
        help: "use `stepped(steps)`, or a `TouchArea` to handle `scroll-event` yourself",
    },
];

/// Whether `element`'s base chain reaches the library component `name`.
fn inherits_library(element: &ElementRc, name: &str) -> bool {
    let mut base = match &element.borrow().base_type {
        ElementType::Component(base) => Rc::clone(base),
        _ => return false,
    };
    loop {
        if base.id == name && is_library(&base) {
            return true;
        }
        let next = match &base.root_element.borrow().base_type {
            ElementType::Component(next) => Rc::clone(next),
            _ => return false,
        };
        base = next;
    }
}

/// The name of the library global `target` belongs to, when it is one.
fn library_global(target: &NamedReference) -> Option<String> {
    let owner = target.element().borrow().enclosing_component.upgrade()?;
    if !owner.is_global() {
        return None;
    }
    let location = owner.root_element.borrow().to_source_location();
    let file = location.source_file?;
    (!config::is_config_file(file.path())).then(|| owner.id.to_string())
}

/// Whether a window can be hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Showing {
    /// `starts-hidden` is the constant `false`, or not set.
    Always,
    /// `starts-hidden` is anything else.
    Hides,
    /// The window has no `starts-hidden` (a lock window): it is neither always shown nor hidden.
    Neither,
}

fn showing(window: &Rc<Component>) -> Showing {
    let mut element = Rc::clone(&window.root_element);
    loop {
        let next = {
            let borrowed = element.borrow();
            if let Some(binding) = borrowed.binding("starts-hidden") {
                let always = matches!(binding.expression, Expression::BoolLiteral(false));
                return if always {
                    Showing::Always
                } else {
                    Showing::Hides
                };
            }
            if borrowed.property_declarations.contains_key("starts-hidden") {
                return Showing::Always;
            }
            match &borrowed.base_type {
                // a `Logic` counts as shown
                ElementType::Component(base) if base.id == "Logic" && is_library(base) => {
                    return Showing::Always;
                }
                ElementType::Component(base) => Rc::clone(&base.root_element),
                _ => return Showing::Neither,
            }
        };
        element = next;
    }
}

/// Whether the window inherits the library's `Logic`.
fn is_logic(window: &Rc<Component>) -> bool {
    let mut element = Rc::clone(&window.root_element);
    loop {
        let next = match &element.borrow().base_type {
            ElementType::Component(base) if base.id == "Logic" && is_library(base) => return true,
            ElementType::Component(base) => Rc::clone(&base.root_element),
            _ => return false,
        };
        element = next;
    }
}

/// Whether the component is declared in the library, not in the config.
fn is_library(component: &Rc<Component>) -> bool {
    component
        .root_element
        .borrow()
        .to_source_location()
        .source_file
        .is_some_and(|file| !config::is_config_file(file.path()))
}

/// The sides (top, bottom, left, right) an `anchors` binding sets, when it is a struct literal of
/// literal booleans; `None` for anything else.
fn literal_anchors(expression: &Expression) -> Option<[bool; 4]> {
    let Expression::Struct { values, .. } = expression else {
        return None;
    };
    let side = |name: &str| match values.get(name) {
        Some(Expression::BoolLiteral(on)) => Some(*on),
        None => Some(false),
        Some(_) => None,
    };
    Some([side("top")?, side("bottom")?, side("left")?, side("right")?])
}

fn is_timer(element: &ElementRc) -> bool {
    matches!(&element.borrow().base_type, ElementType::Builtin(builtin) if builtin.name == "Timer")
}

/// Whether the timer's `running` is true whatever happens: not bound, or bound to `true`.
fn timer_runs_always(element: &ElementRc) -> bool {
    element.borrow().binding("running").is_none_or(|binding| {
        binding.two_way_bindings.is_empty()
            && matches!(
                binding.expression,
                Expression::BoolLiteral(true) | Expression::Invalid
            )
    })
}

/// Whether the timer's `triggered` handler assigns its own `running`: a one-shot timer.
fn stops_itself(timer: &ElementRc) -> bool {
    let mut stops = false;
    if let Some(triggered) = timer.borrow().binding("triggered") {
        triggered.expression.visit_recursive(&mut |expression| {
            if let Expression::SelfAssignment { lhs, .. } = expression
                && let Expression::PropertyReference(target) = &**lhs
            {
                stops |= target.name() == "running" && Rc::ptr_eq(&target.element(), timer);
            }
        });
    }
    stops
}

/// Whether the animation's `iteration-count` is a negative literal.
fn animation_is_endless(animation: &ElementRc) -> bool {
    animation
        .borrow()
        .binding("iteration-count")
        .is_some_and(|binding| match &binding.expression {
            Expression::NumberLiteral(count, _) => *count < 0.0,
            Expression::UnaryOp { sub, op: '-' } => {
                matches!(&**sub, Expression::NumberLiteral(count, _) if *count > 0.0)
            }
            _ => false,
        })
}

/// The assignments inside `expression`, with the property each one assigns.
fn collect_assignments(
    expression: &Expression,
    at: &SourceLocation,
    out: &mut Vec<(NamedReference, SourceLocation)>,
) {
    let Expression::SelfAssignment { lhs, node, .. } = expression else {
        return;
    };
    let mut target = &**lhs;
    while let Expression::StructFieldAccess { base, .. } = target {
        target = base;
    }
    if let Expression::PropertyReference(property) = target {
        let place = node
            .as_ref()
            .map_or_else(|| at.clone(), Spanned::to_source_location);
        out.push((property.clone(), place));
    }
}

/// Whether the value can change: it reads a property, a model row or calls a function.
fn depends_on_properties(expression: &Expression) -> bool {
    let mut depends = false;
    expression.visit_recursive(&mut |each| {
        depends |= matches!(
            each,
            Expression::PropertyReference(_)
                | Expression::RepeaterModelReference { .. }
                | Expression::RepeaterIndexReference { .. }
                | Expression::FunctionCall {
                    function: Callable::Callback(_) | Callable::Function(_),
                    ..
                }
        );
    });
    depends
}

/// Where the first `animate` statement of `statements` that names `property` begins.
fn animate_statement(
    statements: Vec<syntax_nodes::PropertyAnimation>,
    property: &str,
) -> Option<SourceLocation> {
    statements
        .into_iter()
        .find(|statement| {
            statement
                .QualifiedName()
                .any(|name| name.text().to_string().trim() == property)
        })
        .map(|statement| statement.to_source_location())
}

/// Whether the expression is a constant colour with alpha below 1, through the casts the compiler
/// puts around it (a colour literal is its ARGB number).
fn is_translucent(expression: &Expression) -> bool {
    match expression {
        Expression::NumberLiteral(argb, _) => *argb < f64::from(0xff00_0000_u32),
        Expression::Cast { from, .. } => is_translucent(from),
        _ => false,
    }
}

/// Whether the expression is the number 0, through the casts the compiler puts around it.
fn is_zero(expression: &Expression) -> bool {
    match expression {
        Expression::NumberLiteral(value, _) => *value == 0.0,
        Expression::Cast { from, .. } => is_zero(from),
        _ => false,
    }
}

fn is_false(expression: &Expression) -> bool {
    match expression {
        Expression::BoolLiteral(value) => !*value,
        Expression::Cast { from, .. } => is_false(from),
        _ => false,
    }
}

/// Whether a comment on the line of `at` or the line before allows `rule`.
fn allowed(files: &Files, at: At, rule: &str) -> bool {
    let Some(file) = files.files.get(at.file) else {
        return false;
    };
    let lines: Vec<&str> = file.text.lines().collect();
    let this = at
        .place
        .line
        .checked_sub(1)
        .and_then(|line| lines.get(line));
    let before = at
        .place
        .line
        .checked_sub(2)
        .and_then(|line| lines.get(line));
    [before, this]
        .into_iter()
        .flatten()
        .any(|line| allows(line, rule))
}

/// Whether `line` holds `// atria: allow(…)` naming `rule`.
fn allows(line: &str, rule: &str) -> bool {
    const MARKER: &str = "atria: allow(";
    let Some((_, after)) = line.split_once("//") else {
        return false;
    };
    let Some((_, after)) = after.split_once(MARKER) else {
        return false;
    };
    let Some((names, _)) = after.split_once(')') else {
        return false;
    };
    names.split(',').any(|name| name.trim() == rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allow_comment_names_its_rules() {
        assert!(allows("    // atria: allow(for-long)", "for-long"));
        assert!(allows("x: 1; // atria: allow(a, for-long)", "for-long"));
        assert!(!allows("// atria: allow(for-long)", "activity-missing"));
        assert!(!allows("// allow(for-long)", "for-long"));
        assert!(!allows("atria: allow(for-long)", "for-long"));
    }

    use std::path::PathBuf;
    use std::sync::Arc;

    use crate::Shell;
    use crate::services::tests::sample::{Backend, Sample};

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/configs")
    }

    /// The built-in services and the test service, on the config in `dir`.
    fn shell(dir: &Path) -> Shell {
        Shell::builder()
            .service::<Sample>(Arc::new(Backend::default()))
            .config_dir(dir)
            .build()
            .unwrap()
    }

    /// The lints of the config in `dir`, which must check clean.
    fn all_in(dir: &Path) -> Vec<Diagnostic> {
        let shell = shell(dir);
        let checked = shell.check().unwrap();
        assert!(
            !checked.failed(),
            "{}: {:?}",
            dir.display(),
            checked.diagnostics
        );
        shell.lint_for(false).unwrap()
    }

    /// The `rule` lints of the config in `dir`, as `rule line:column`: a rule added later may
    /// fire on the same config.
    fn found_in(dir: &Path, rule: &str) -> Vec<String> {
        all_in(dir)
            .iter()
            .filter(|lint| lint.code == Some(rule))
            .map(|lint| {
                let place = lint.primary.as_ref().and_then(|span| span.place).unwrap();
                format!("{rule} {}:{}", place.line, place.column)
            })
            .collect()
    }

    /// The `rule` lints of `tests/configs/lint-<rule>`.
    fn found(rule: &str) -> Vec<String> {
        found_in(&fixtures().join(format!("lint-{rule}")), rule)
    }

    /// The printed `rule` lints of `tests/configs/lint-<rule>`, help lines included.
    fn printed(rule: &str) -> String {
        all_in(&fixtures().join(format!("lint-{rule}")))
            .iter()
            .filter(|lint| lint.code == Some(rule))
            .map(crate::check::line)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_lint_spans_the_element_at_fault() {
        let dir = fixtures().join("lint-timer-while-hidden");
        let source = std::fs::read_to_string(dir.join("shell.slint")).unwrap();
        let lints = all_in(&dir);
        let timers: Vec<_> = (lints.iter())
            .filter(|lint| lint.message.starts_with("this `Timer`"))
            .collect();
        assert_ne!(timers, Vec::<&Diagnostic>::new());
        for lint in timers {
            let place = lint.primary.as_ref().unwrap().place.unwrap();
            // the element's span is its qualified name and the space after it
            let text = source.get(place.start..place.end);
            assert_eq!(text.map(str::trim_end), Some("Timer"));
        }
    }

    #[test]
    fn every_fixture_shows_only_its_rule() {
        for rule in RULES.iter().map(|rule| rule.name) {
            let lints = all_in(&fixtures().join(format!("lint-{rule}")));
            let others: Vec<_> = lints
                .iter()
                .filter(|lint| lint.code != Some(rule))
                .collect();
            assert!(others.is_empty(), "lint-{rule} also shows {others:?}");
        }
    }

    #[test]
    fn every_rule_has_its_fixture() {
        for rule in RULES.iter().map(|rule| rule.name) {
            assert!(
                fixtures()
                    .join(format!("lint-{rule}/shell.slint"))
                    .is_file(),
                "{rule}"
            );
        }
    }

    #[test]
    #[ignore = "needs docs/guide"]
    fn the_guide_and_the_reference_name_every_rule() {
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide");
        let guide = std::fs::read_to_string(docs.join("lints.md")).unwrap();
        let reference = std::fs::read_to_string(docs.join("reference/lints.md")).unwrap();
        for rule in RULES.iter().map(|rule| rule.name) {
            assert!(guide.contains(&format!("### `{rule}`")), "lints.md: {rule}");
            assert!(
                reference.contains(&format!("| [`{rule}`](../lints.md#{rule}) |")),
                "reference/lints.md: {rule}"
            );
        }
    }

    #[test]
    fn every_property_an_activity_fills_names_an_element() {
        let shell = shell(&fixtures());
        for global in shell
            .registry
            .definitions()
            .flat_map(|definition| &definition.globals)
        {
            for property in &global.properties {
                if let Some(element) = property.activity {
                    assert!(
                        shell.registry.tables().element(element).is_some(),
                        "{}.{} names {element}",
                        global.name,
                        property.name
                    );
                }
            }
        }
    }

    #[test]
    fn data_only_an_activity_fills_is_missing_without_its_element() {
        assert_eq!(found("activity-missing"), ["activity-missing 10:18"]);
        let text = printed("activity-missing");
        assert!(
            text.contains("no window places `NetworkSecretAgent`"),
            "{text}"
        );
        assert!(
            text.contains("help: place `NetworkSecretAgent {}` in a `Logic` window"),
            "{text}"
        );
        let placed = tempfile::tempdir().unwrap();
        std::fs::write(
            placed.path().join("shell.slint"),
            "import { LayerWindow, Logic } from \"@atria/lib.slint\";\n\
             import { Network, NetworkSecretAgent } from \"@atria/network.slint\";\n\
             export component Agents inherits Logic { NetworkSecretAgent { } }\n\
             export component Dialog inherits LayerWindow { Text { text: Network.secret-request.id; } }\n",
        )
        .unwrap();
        assert_eq!(
            found_in(placed.path(), "activity-missing"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_query_in_a_handler_is_flagged() {
        assert_eq!(
            found("query-in-handler"),
            ["query-in-handler 15:34", "query-in-handler 22:32"]
        );
    }

    #[test]
    fn a_server_outside_a_logic_window_is_flagged() {
        assert_eq!(
            found("activity-outside-logic"),
            ["activity-outside-logic 12:5", "activity-outside-logic 13:5"]
        );
    }

    #[test]
    fn a_callback_spelled_like_an_event_that_is_none_is_flagged_and_one_that_only_starts_like_the_global_is_not()
     {
        assert_eq!(
            found("event-unknown"),
            ["event-unknown 8:5", "event-unknown 9:5"]
        );
        let text = printed("event-unknown");
        assert!(text.contains("did you mean `power-battery-low`?"), "{text}");
        assert!(!text.contains("power-countdown"), "{text}");
    }

    #[test]
    fn an_event_handler_with_other_arguments_is_given_the_line_to_paste() {
        assert_eq!(found("event-signature"), ["event-signature 7:5"]);
        let text = printed("event-signature");
        assert!(
            text.contains("help: declare it as `callback power-battery-low(level: float);`"),
            "{text}"
        );
    }

    #[test]
    fn a_timer_and_an_endless_animation_run_in_a_window_that_hides() {
        assert_eq!(
            found("timer-while-hidden"),
            ["timer-while-hidden 9:5", "timer-while-hidden 11:17"]
        );
    }

    #[test]
    fn an_assignment_removes_a_binding_that_follows_other_properties() {
        assert_eq!(found("bound-assigned"), ["bound-assigned 14:13"]);
    }

    #[test]
    fn animating_a_size_is_hinted_where_a_layout_runs() {
        assert_eq!(
            found("size-animated"),
            [
                "size-animated 10:13",
                "size-animated 20:9",
                "size-animated 34:13"
            ]
        );
    }

    #[test]
    fn an_allow_on_a_component_covers_every_animated_size_inside_it() {
        assert_eq!(
            found_in(
                &fixtures().join("lint-size-animated-component"),
                "size-animated"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_rotation_and_a_scale_are_flagged_and_an_origin_alone_is_not() {
        assert_eq!(
            found("transform-not-drawn"),
            ["transform-not-drawn 8:29", "transform-not-drawn 9:26"]
        );
        let text = printed("transform-not-drawn");
        assert!(
            text.contains(
                "`transform-scale` is not drawn by the software renderer this check assumes"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_backdrop_blur_is_flagged_and_an_allowed_one_is_not() {
        assert_eq!(
            found("backdrop-blur-not-drawn"),
            ["backdrop-blur-not-drawn 8:24"]
        );
        let text = printed("backdrop-blur-not-drawn");
        assert!(
            text.contains(
                "`backdrop-blur` is not drawn by the software renderer this check assumes"
            ),
            "{text}"
        );
        assert!(text.contains("help: "), "{text}");
    }

    #[test]
    fn the_gpu_renderer_draws_a_backdrop_blur_so_the_lint_is_silent() {
        let dir = fixtures().join("lint-backdrop-blur-not-drawn");
        let lints = |gpu| {
            shell(&dir)
                .lint_for(gpu)
                .unwrap()
                .iter()
                .filter(|lint| lint.code == Some("backdrop-blur-not-drawn"))
                .count()
        };
        assert_eq!(lints(false), 1);
        assert_eq!(lints(true), 0);
    }

    #[test]
    fn the_gpu_renderer_draws_transforms_so_the_lint_is_silent() {
        let dir = fixtures().join("lint-transform-not-drawn");
        let lints = |gpu| {
            shell(&dir)
                .lint_for(gpu)
                .unwrap()
                .iter()
                .filter(|lint| lint.code == Some("transform-not-drawn"))
                .count()
        };
        assert_eq!(lints(false), 2);
        assert_eq!(lints(true), 0);
    }

    #[test]
    fn an_invisible_element_that_sizes_its_parent_is_flagged() {
        assert_eq!(
            found("measure-while-hidden"),
            ["measure-while-hidden 11:13", "measure-while-hidden 30:5"]
        );
    }

    #[test]
    fn a_for_over_a_long_list_outside_a_list_view_is_hinted() {
        assert_eq!(found("for-long"), ["for-long 10:35"]);
    }

    #[test]
    fn a_rate_ask_that_a_shorter_read_in_its_scope_overrides_is_flagged() {
        assert_eq!(
            found("rate-overridden"),
            ["rate-overridden 12:40", "rate-overridden 18:18"]
        );
        let printed = printed("rate-overridden");
        assert!(
            printed.contains(
                "System.memory-every(3s) has no effect: `System.memory` at shell.slint:11 asks every 2 s in the same window, and the shortest interval wins"
            ),
            "{printed}"
        );
        assert!(
            printed.contains("`System.memory-every(2s)` at shell.slint:17"),
            "{printed}"
        );
    }

    #[test]
    fn restarting_a_timer_that_nothing_starts_is_flagged() {
        assert_eq!(
            found("timer-restarted-while-stopped"),
            [
                "timer-restarted-while-stopped 40:19",
                "timer-restarted-while-stopped 41:31"
            ]
        );
    }

    #[test]
    fn a_misspelt_list_field_is_flagged() {
        assert_eq!(
            found("list-field-unknown"),
            ["list-field-unknown 11:28", "list-field-unknown 13:28"]
        );
        let text = printed("list-field-unknown");
        assert!(
            text.contains("`di` is not a field of `NetworkDevice`"),
            "{text}"
        );
        assert!(text.contains("help: the fields are "), "{text}");
    }

    #[test]
    fn a_reveal_edge_on_a_window_with_no_edge_is_flagged() {
        assert_eq!(
            found("reveal-edge-without-edge"),
            [
                "reveal-edge-without-edge 22:18",
                "reveal-edge-without-edge 28:18",
                "reveal-edge-without-edge 33:18"
            ]
        );
    }

    #[test]
    fn a_lock_window_with_a_translucent_background_is_flagged() {
        assert_eq!(
            found("lock-transparent"),
            ["lock-transparent 13:17", "lock-transparent 17:17"]
        );
    }

    #[test]
    fn a_component_of_the_config_named_lock_window_is_not_the_library_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("shell.slint"),
            "import { LayerWindow } from \"@atria/lib.slint\";\n\
             component LockWindow inherits LayerWindow { background: #20202080; }\n\
             export component Mine inherits LockWindow { }\n",
        )
        .unwrap();
        assert_eq!(
            found_in(dir.path(), "lock-transparent"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_shown_while_that_reads_a_watched_property_no_logic_window_reads_is_flagged() {
        assert_eq!(
            found("shown-while-reads-watched"),
            ["shown-while-reads-watched 19:18"]
        );
    }

    #[test]
    fn a_shown_while_on_a_window_that_starts_shown_is_flagged() {
        assert_eq!(
            found("shown-while-starts-shown"),
            [
                "shown-while-starts-shown 18:18",
                "shown-while-starts-shown 22:18",
                "shown-while-starts-shown 26:5"
            ]
        );
    }

    #[test]
    fn a_handler_that_replaces_a_secret_fields_own_is_flagged() {
        assert_eq!(
            found("secret-field-handler-replaced"),
            [
                "secret-field-handler-replaced 11:9",
                "secret-field-handler-replaced 12:9",
                "secret-field-handler-replaced 18:9"
            ]
        );
    }

    #[test]
    fn a_handler_that_replaces_a_click_areas_own_is_flagged() {
        assert_eq!(
            found("click-area-handler-replaced"),
            [
                "click-area-handler-replaced 12:9",
                "click-area-handler-replaced 13:9",
                "click-area-handler-replaced 19:9"
            ]
        );
    }
}
