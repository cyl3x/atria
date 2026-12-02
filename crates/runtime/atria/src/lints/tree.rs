//! The adapter from the compiler's object tree to the view, and the helpers that read the tree.
//! It is the only file that imports the compiler's types, which a Slint upgrade may change:
//! `object_tree`'s `Document`, `Component`, `Element`, `BindingExpression` and
//! `PropertyAnimation`; `expression_tree`'s `Expression`, `Callable`, `TwoWayBinding` and
//! `NamedReference`; `diagnostics`' `SourceLocation`; and `parser`'s
//! `syntax_nodes::PropertyAnimation`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    rc::Rc,
    time::Duration,
};

use i_slint_compiler::{
    builtin_functions::BuiltinFunction,
    diagnostics::{ByteFormat, SourceFile, SourceLocation, Spanned},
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

use atria_core::Place;
use atria_core::definition::GlobalDef;
use atria_core::runtime::Tables;

use super::view::{
    Animate, Arg, Assign, At, Base, Code, CodeKind, Component as ViewComponent, Config, Declared,
    Element, File, Files, Kind, Literal, Reached, Removed, Repeat, Row, Showing, Timer, TimerCall,
    TimerKind, TimerState, Use, UseKind, Window,
};
use crate::config::{self, Resolved};

/// A component reached from a window, and whether it sits under an `if` or a `for` over a
/// condition at some use: what it holds may not exist.
pub(super) struct Reach {
    pub(super) component: Rc<Component>,
    pub(super) conditional: bool,
}

/// The files the places point into, indexed in the order they are first met.
pub(super) struct Places {
    root: SourcePath,
    pub(super) files: Files,
    paths: Vec<SourcePath>,
}

impl Places {
    pub(super) fn new(root: &SourcePath) -> Self {
        Self {
            root: root.clone(),
            files: Files { files: Vec::new() },
            paths: Vec::new(),
        }
    }

    /// `None` without a file or a native path.
    pub(super) fn at(&mut self, location: &SourceLocation) -> Option<At> {
        let file = self.file(location.source_file.as_ref()?)?;
        Some(At {
            file,
            place: config::place(location)?,
        })
    }

    /// A place of no extent, at byte `offset` of `file`.
    pub(super) fn at_offset(&mut self, file: &SourceFile, offset: usize) -> Option<At> {
        let (line, column) = file.line_column(offset, ByteFormat::Utf8);
        Some(At {
            file: self.file(file)?,
            place: Place {
                start: offset,
                end: offset,
                line,
                column,
            },
        })
    }

    fn file(&mut self, file: &SourceFile) -> Option<usize> {
        let path = file.path();
        if let Some(index) = self.paths.iter().position(|known| known == path) {
            return Some(index);
        }
        let native = path.as_native_path()?;
        let config = config::is_config_file(path) && *path != self.root;
        self.paths.push(path.clone());
        self.files.files.push(File {
            path: native.to_owned(),
            config,
            text: if config {
                file.source().unwrap_or_default().to_owned()
            } else {
                String::new()
            },
        });
        Some(self.paths.len() - 1)
    }

    /// The `component` keyword of the declaration `element` is written in: a comment there
    /// silences a rule for everything inside the component.
    pub(super) fn declaration(&mut self, element: &ElementRc) -> Option<At> {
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
                return self.at_offset(&each.source_file, usize::from(start));
            }
            node = each.parent();
        }
        None
    }
}

/// The view of the resolved config, or `None` when the compile has no root.
pub(super) fn view<'d>(
    resolved: &Resolved,
    globals: Vec<&'d GlobalDef>,
    tables: &'d Tables,
    places: Places,
) -> Option<Config<'d>> {
    let root = resolved.root()?;
    let roots: Vec<Rc<Component>> = root.exported_roots().collect();
    let reaches: Vec<Vec<Reach>> = roots.iter().map(reach).collect();
    let mut components: Vec<Rc<Component>> = Vec::new();
    for each in reaches.iter().flatten() {
        if !components
            .iter()
            .any(|known| Rc::ptr_eq(known, &each.component))
        {
            components.push(Rc::clone(&each.component));
        }
    }
    let position = |component: &Rc<Component>| {
        components
            .iter()
            .position(|known| Rc::ptr_eq(known, component))
    };

    // each component's elements in a row, a parent before its children
    let mut all: Vec<(usize, Option<usize>, ElementRc)> = Vec::new();
    let mut ranges = Vec::new();
    let mut indexes: HashMap<usize, usize> = HashMap::new();
    for (index, component) in components.iter().enumerate() {
        let start = all.len();
        let mut pending = vec![(Rc::clone(&component.root_element), None)];
        while let Some((element, parent)) = pending.pop() {
            let at = all.len();
            pending.extend(
                element
                    .borrow()
                    .children
                    .iter()
                    .rev()
                    .map(|child| (Rc::clone(child), Some(at))),
            );
            indexes.insert(Rc::as_ptr(&element).addr(), at);
            all.push((index, parent, element));
        }
        ranges.push(start..all.len());
    }

    let mut builder = Builder {
        places,
        indexes,
        timers: Vec::new(),
        timer_keys: BTreeMap::new(),
    };
    let mut view_components = Vec::new();
    for (component, range) in components.iter().zip(ranges) {
        let library = is_library(component);
        view_components.push(ViewComponent {
            name: component.id.to_string(),
            library,
            root: range.start,
            elements: range,
            callbacks: if library {
                Vec::new()
            } else {
                builder.callbacks(component)
            },
        });
    }
    let mut elements = Vec::new();
    for (component, parent, element) in &all {
        elements.push(builder.element(*component, *parent, element, &components));
    }
    let windows = roots
        .iter()
        .zip(&reaches)
        .filter_map(|(window, reached)| {
            Some(Window {
                component: position(window)?,
                kind: Kind::Other,
                showing: showing(window),
                anchors: anchors(window),
                reached: reached
                    .iter()
                    .filter_map(|each| {
                        Some(Reached {
                            component: position(&each.component)?,
                            conditional: each.conditional,
                        })
                    })
                    .collect(),
            })
        })
        .collect();
    let mut config = Config {
        globals,
        tables,
        files: Files { files: Vec::new() },
        windows,
        components: view_components,
        elements,
        timers: builder.timers,
        placed: BTreeSet::new(),
        followed: Vec::new(),
    };
    config.files = builder.places.files;
    config.index();
    Some(config)
}

/// The first `anchors` binding up the chain when it is a literal; every side false when unbound.
fn anchors(window: &Rc<Component>) -> Option<[bool; 4]> {
    let mut element = Rc::clone(&window.root_element);
    loop {
        let next = {
            let borrowed = element.borrow();
            if let Some(binding) = borrowed.binding("anchors") {
                return literal_anchors(&binding.expression);
            }
            match &borrowed.base_type {
                ElementType::Component(base) => Rc::clone(&base.root_element),
                _ => return Some([false; 4]),
            }
        };
        element = next;
    }
}

/// The constant a binding is, through the casts the compiler puts around it.
fn literal(expression: &Expression) -> Option<Literal> {
    match expression {
        Expression::BoolLiteral(value) => Some(Literal::Bool(*value)),
        Expression::NumberLiteral(value, Unit::Ms) => Some(Literal::Millis(*value)),
        Expression::NumberLiteral(value, _) => Some(Literal::Number(*value)),
        Expression::StringLiteral(text) => Some(Literal::String(text.to_string())),
        Expression::Cast { from, .. } => literal(from),
        _ => None,
    }
}

/// The assignment `expression` is, with its node, and the property it assigns.
fn assignment(expression: &Expression) -> Option<(NamedReference, Option<SourceLocation>)> {
    let Expression::SelfAssignment { lhs, node, .. } = expression else {
        return None;
    };
    let mut target = &**lhs;
    while let Expression::StructFieldAccess { base, .. } = target {
        target = base;
    }
    let Expression::PropertyReference(property) = target else {
        return None;
    };
    Some((
        property.clone(),
        node.as_ref().map(Spanned::to_source_location),
    ))
}

/// Whether the timer's `running` is written in the config's source, as the constant `false`, and
/// whether a `running <=>` is. The lowered timer has no bindings left to read.
fn timer_running(timer: &ElementRc) -> Option<(Option<bool>, bool)> {
    let element = timer.borrow();
    let debug = element.debug.first()?;
    let written = debug.node.Binding().find_map(|binding| {
        (binding.child_token(SyntaxKind::Identifier)?.text() == "running")
            .then(|| binding.BindingExpression().text().to_string())
    });
    let two_way = debug.node.TwoWayBinding().any(|binding| {
        binding
            .child_token(SyntaxKind::Identifier)
            .is_some_and(|name| name.text() == "running")
    });
    Some((
        written.map(|value| value.trim().trim_end_matches(';').trim() == "false"),
        two_way,
    ))
}

struct Builder {
    places: Places,
    /// An element's address to its index in `Config::elements`.
    indexes: HashMap<usize, usize>,
    timers: Vec<Timer>,
    /// A timer is named by where it is written: Slint's two copies of one are one.
    timer_keys: BTreeMap<(SourcePath, usize), usize>,
}

impl Builder {
    fn callbacks(&mut self, component: &Rc<Component>) -> Vec<Declared> {
        let mut callbacks = Vec::new();
        for (name, declaration) in &component.root_element.borrow().property_declarations {
            let Type::Callback(signature) = &declaration.property_type else {
                continue;
            };
            if declaration.visibility == PropertyVisibility::Private {
                continue;
            }
            let Some(location) = declaration.node.as_ref().map(Spanned::to_source_location) else {
                continue;
            };
            callbacks.push(Declared {
                name: name.to_string(),
                args: signature.args.iter().map(ToString::to_string).collect(),
                at: self.places.at(&location),
            });
        }
        callbacks
    }

    fn element(
        &mut self,
        component: usize,
        parent: Option<usize>,
        element: &ElementRc,
        components: &[Rc<Component>],
    ) -> Element {
        let element_location = element_location(element);
        let at = self.places.at(&element_location);
        let code = self.code(element, at, &element_location);
        let animations = self.animations(element, &element_location);
        let declaration = if animations
            .iter()
            .any(|animate| matches!(animate.property.as_str(), "width" | "height"))
        {
            self.places.declaration(element)
        } else {
            None
        };
        let borrowed = element.borrow();
        let base = match &borrowed.base_type {
            ElementType::Builtin(builtin) => Base::Builtin(builtin.name.to_string()),
            ElementType::Component(base) => components
                .iter()
                .position(|known| Rc::ptr_eq(known, base))
                .map_or(Base::Other, Base::Component),
            _ => Base::Other,
        };
        Element {
            component,
            parent,
            children: borrowed
                .children
                .iter()
                .filter_map(|child| self.indexes.get(&Rc::as_ptr(child).addr()).copied())
                .collect(),
            base,
            repeat: borrowed.repeated.as_ref().map(|repeated| {
                if repeated.is_conditional_element {
                    Repeat::If
                } else if repeated.is_listview.is_some() {
                    Repeat::ListView
                } else {
                    Repeat::For
                }
            }),
            at,
            declaration,
            code,
            animations,
            timer: is_timer(element).then(|| TimerState {
                always: timer_runs_always(element),
                stops_itself: stops_itself(element),
            }),
        }
    }

    /// The bindings, then the `changed` handlers, states, `init` code of a root and the model.
    fn code(
        &mut self,
        handle: &ElementRc,
        element_at: Option<At>,
        element_location: &SourceLocation,
    ) -> Vec<Code> {
        let mut codes = Vec::new();
        let element = handle.borrow();
        for (name, binding) in element.bindings_including_synthetic() {
            let binding = binding.borrow();
            let location = binding
                .span
                .clone()
                .unwrap_or_else(|| element_location.clone());
            let at = self.places.at(&location);
            let handler = matches!(
                element
                    .lookup_property(name, PropertyLookupMode::InternalName)
                    .property_type,
                Type::Callback(_)
            );
            let (kind, literal, two_way) = if handler {
                (CodeKind::Handler, None, false)
            } else {
                (
                    CodeKind::Binding,
                    literal(&binding.expression),
                    !binding.two_way_bindings.is_empty(),
                )
            };
            codes.push(self.expression(
                kind,
                name.to_string(),
                at,
                &binding.expression,
                (literal, two_way),
            ));
        }
        for (name, expressions) in &element.change_callbacks {
            for expression in expressions.borrow().iter() {
                codes.push(self.expression(
                    CodeKind::Changed,
                    name.to_string(),
                    element_at,
                    expression,
                    (None, false),
                ));
            }
        }
        for state in &element.states {
            let conditions = state.condition.iter();
            let changes = state
                .property_changes
                .iter()
                .map(|(_, expression, _)| expression);
            for expression in conditions.chain(changes) {
                codes.push(self.expression(
                    CodeKind::State,
                    String::new(),
                    element_at,
                    expression,
                    (None, false),
                ));
            }
        }
        if let Some(component) = element.enclosing_component.upgrade()
            && Rc::ptr_eq(&component.root_element, handle)
        {
            for expression in component.init_code.borrow().iter() {
                codes.push(self.expression(
                    CodeKind::Init,
                    String::new(),
                    element_at,
                    expression,
                    (None, false),
                ));
            }
        }
        if let Some(repeated) = &element.repeated {
            codes.push(self.expression(
                CodeKind::Model,
                String::new(),
                element_at,
                &repeated.model,
                (None, false),
            ));
        }
        codes
    }

    fn expression(
        &mut self,
        kind: CodeKind,
        name: String,
        at: Option<At>,
        expression: &Expression,
        (literal, two_way): (Option<Literal>, bool),
    ) -> Code {
        let mut uses = Vec::new();
        let mut assigns = Vec::new();
        let mut timers = Vec::new();
        expression.visit_recursive(&mut |inner| {
            if let Some(target) = reference(inner)
                && let Some(global) = library_global(target)
            {
                uses.push(self.used(inner, target, global));
            }
            if let Some((target, node)) = assignment(inner) {
                assigns.push(self.assign(&target, node.as_ref()));
            }
            if let Some((timer, action)) = timer_call(inner)
                && let Some(call) = self.timer_call(&timer, action)
            {
                timers.push(call);
            }
        });
        Code {
            kind,
            name,
            at,
            literal,
            two_way,
            uses,
            assigns,
            timers,
        }
    }

    fn used(&mut self, inner: &Expression, target: &NamedReference, global: String) -> Use {
        let name = target.name().to_string();
        let Expression::FunctionCall {
            function,
            arguments,
            source_location,
        } = inner
        else {
            return Use {
                global,
                name,
                kind: UseKind::Read,
                args: Vec::new(),
                at: None,
                row: None,
            };
        };
        let callback = matches!(function, Callable::Callback(_));
        let signature = match target.ty() {
            Type::Callback(signature) | Type::Function(signature) => Some(signature),
            _ => None,
        };
        let row = (callback && global == "Lists")
            .then(|| {
                let Type::Callback(signature) = target.ty() else {
                    return None;
                };
                let Some(Type::Array(row)) = signature.args.first() else {
                    return None;
                };
                let Type::Struct(row) = &**row else {
                    return None;
                };
                let StructName::User { name, .. } = &row.name else {
                    return None;
                };
                Some(Row {
                    name: name.to_string(),
                    fields: row.fields.keys().map(ToString::to_string).collect(),
                })
            })
            .flatten();
        let args = arguments
            .iter()
            .enumerate()
            .map(|(index, argument)| {
                let name = signature
                    .as_ref()
                    .and_then(|signature| signature.arg_names.get(index))
                    .map_or_else(String::new, ToString::to_string);
                let mut fields = Vec::new();
                if row.is_some() && name == "conditions" {
                    argument.visit_recursive(&mut |inner| {
                        fields.extend(condition_field(inner));
                    });
                }
                Arg {
                    literal: literal(argument),
                    name,
                    fields,
                }
            })
            .collect();
        Use {
            global,
            name,
            kind: if callback {
                UseKind::Callback
            } else {
                UseKind::Function
            },
            args,
            at: source_location
                .as_ref()
                .and_then(|location| self.places.at(location)),
            row,
        }
    }

    fn assign(&mut self, target: &NamedReference, node: Option<&SourceLocation>) -> Assign {
        let owner = target.element();
        let owner = owner.borrow();
        let removes = owner.binding(target.name()).map(|binding| {
            let callback = matches!(
                owner
                    .lookup_property(target.name(), PropertyLookupMode::InternalName)
                    .property_type,
                Type::Callback(_)
            );
            Removed {
                at: binding.span.as_ref().and_then(|span| self.places.at(span)),
                follows: !callback
                    && binding.two_way_bindings.is_empty()
                    && depends_on_properties(&binding.expression),
            }
        });
        Assign {
            name: target.name().to_string(),
            at: node.and_then(|node| self.places.at(node)),
            removes,
        }
    }

    fn timer_call(&mut self, timer: &ElementRc, action: TimerAction) -> Option<TimerCall> {
        let key = element_key(timer)?;
        let index = if let Some(index) = self.timer_keys.get(&key) {
            *index
        } else {
            let (written, two_way) = timer_running(timer)?;
            self.timers.push(Timer { written, two_way });
            self.timer_keys.insert(key, self.timers.len() - 1);
            self.timers.len() - 1
        };
        let (kind, at) = match action {
            TimerAction::Start => (TimerKind::Start, None),
            TimerAction::Stop => (TimerKind::Stop, None),
            TimerAction::Restart(location) => (
                TimerKind::Restart,
                location.and_then(|location| self.places.at(&location)),
            ),
        };
        Some(TimerCall {
            timer: index,
            kind,
            at,
        })
    }

    /// The animations of the element's bindings, then of its transitions.
    fn animations(
        &mut self,
        handle: &ElementRc,
        element_location: &SourceLocation,
    ) -> Vec<Animate> {
        let mut animations = Vec::new();
        let element = handle.borrow();
        for (name, binding) in element.bindings_including_synthetic() {
            let binding = binding.borrow();
            if let Some(PropertyAnimation::Static(animation)) = &binding.animation {
                let location = binding
                    .span
                    .clone()
                    .unwrap_or_else(|| element_location.clone());
                let statement = if matches!(name.as_str(), "width" | "height") {
                    let statements = element
                        .debug
                        .iter()
                        .flat_map(|debug| debug.node.PropertyAnimation())
                        .collect::<Vec<_>>();
                    animate_statement(statements, name)
                } else {
                    None
                };
                animations.push(Animate {
                    property: name.to_string(),
                    at: self.places.at(&location),
                    statement: statement.and_then(|statement| self.places.at(&statement)),
                    endless: animation_is_endless(animation),
                });
            }
        }
        for transition in &element.transitions {
            for (target, location, animation) in &transition.property_animations {
                let name = target.name();
                let statement = if matches!(name.as_str(), "width" | "height") {
                    animate_statement(transition.node.PropertyAnimation().collect(), name)
                } else {
                    None
                };
                animations.push(Animate {
                    property: name.to_string(),
                    at: self.places.at(location),
                    statement: statement.and_then(|statement| self.places.at(&statement)),
                    endless: animation_is_endless(animation),
                });
            }
        }
        animations
    }
}

/// How the config uses one `Timer`: where it restarts it, and whether anything starts it.
pub(super) struct TimerUse {
    pub(super) timer: ElementRc,
    pub(super) restarts: Vec<SourceLocation>,
    pub(super) starts: bool,
    pub(super) stops: bool,
}

/// What an expression does to a timer: the timer and whether it starts, stops or restarts it.
pub(super) enum TimerAction {
    Start,
    Stop,
    /// With the place of the call, when the compiler kept it.
    Restart(Option<SourceLocation>),
}

/// The timer `expression` starts, stops, restarts or assigns `running`, and how. An assignment of
/// anything but `false` counts as a start.
pub(super) fn timer_call(expression: &Expression) -> Option<(ElementRc, TimerAction)> {
    match expression {
        Expression::FunctionCall {
            function: Callable::Builtin(function),
            arguments,
            source_location,
        } => {
            let call = match function {
                BuiltinFunction::StartTimer => TimerAction::Start,
                BuiltinFunction::StopTimer => TimerAction::Stop,
                BuiltinFunction::RestartTimer => TimerAction::Restart(source_location.clone()),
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
                TimerAction::Stop
            } else {
                TimerAction::Start
            };
            Some((target.element(), call))
        }
        _ => None,
    }
}

/// Where the element is written, which names it across the lowered copies Slint makes of a timer
/// (the one its calls point to and the one its assignments point to are two elements).
pub(super) fn element_key(element: &ElementRc) -> Option<(SourcePath, usize)> {
    let at = element.borrow().debug.first()?.node.to_source_location();
    Some((at.source_file?.path().to_owned(), at.span.offset))
}

/// Whether the timer's `running` is the constant `false` in the config's source, or not written
/// there and so true until stopped. The lowered timer has no bindings left to read.
pub(super) fn timer_starts_stopped(timer: &ElementRc, stops: bool) -> bool {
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
pub(super) fn reach(window: &Rc<Component>) -> Vec<Reach> {
    let mut reached: Vec<Reach> = Vec::new();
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
        reached.push(Reach {
            component,
            conditional,
        });
    }
    reached
}

/// Every element of `component`, its root first, not those of the components it uses.
pub(super) fn elements(component: &Component) -> Vec<ElementRc> {
    let mut all = Vec::new();
    let mut pending = vec![Rc::clone(&component.root_element)];
    while let Some(element) = pending.pop() {
        pending.extend(element.borrow().children.iter().rev().map(Rc::clone));
        all.push(element);
    }
    all
}

/// Whether `element` is a layout, or inherits one.
pub(super) fn is_layout(element: &ElementRc) -> bool {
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
pub(super) fn holds_layout(element: &ElementRc) -> bool {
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
pub(super) fn reaches_layout(element: &ElementRc) -> bool {
    i_slint_compiler::object_tree::find_parent_element(element)
        .is_some_and(|parent| is_layout(&parent))
        || holds_layout(element)
}

/// Whether `element` is inside an `if` or a `for` of its component, which decides whether it
/// exists.
pub(super) fn under_condition(element: &ElementRc) -> bool {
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
pub(super) fn each_binding(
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

pub(super) fn element_location(element: &ElementRc) -> SourceLocation {
    element.borrow().to_source_location()
}

/// Calls `visit` with every expression of `element`, and each one inside those, with the place
/// of the binding it is in (the element's, where there is none): its bindings, handlers and
/// functions, the model of its `for`, its `changed` handlers and states, and, on a component's
/// root, its `init` code.
pub(super) fn each_expression(
    handle: &ElementRc,
    mut visit: impl FnMut(&Expression, &SourceLocation),
) {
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
pub(super) fn each_dependency_expression(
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
pub(super) fn each_expression_except_model(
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
pub(super) fn each_handler(
    handle: &ElementRc,
    visit: &mut dyn FnMut(&Expression, &SourceLocation),
) {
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
pub(super) fn string_literal(expression: &Expression) -> Option<String> {
    match expression {
        Expression::StringLiteral(text) => Some(text.to_string()),
        Expression::Cast { from, .. } => string_literal(from),
        _ => None,
    }
}

/// The literal field a condition names: the first argument of `Lists.equals(…)` and its
/// siblings, or the `field` of a `ListCondition` written out.
pub(super) fn condition_field(expression: &Expression) -> Option<String> {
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

/// The value of a constant duration, through the casts the compiler puts around it.
pub(super) fn duration_literal(expression: &Expression) -> Option<Duration> {
    match expression {
        Expression::NumberLiteral(millis, Unit::Ms) => {
            Duration::try_from_secs_f64(*millis / 1000.0).ok()
        }
        Expression::Cast { from, .. } => duration_literal(from),
        _ => None,
    }
}

/// The property or callback an expression reads or calls.
pub(super) fn reference(expression: &Expression) -> Option<&NamedReference> {
    match expression {
        Expression::PropertyReference(target)
        | Expression::FunctionCall {
            function: Callable::Callback(target) | Callable::Function(target),
            ..
        } => Some(target),
        _ => None,
    }
}

/// Whether `element`'s base chain reaches the library component `name`.
pub(super) fn inherits_library(element: &ElementRc, name: &str) -> bool {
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
pub(super) fn library_global(target: &NamedReference) -> Option<String> {
    let owner = target.element().borrow().enclosing_component.upgrade()?;
    if !owner.is_global() {
        return None;
    }
    let location = owner.root_element.borrow().to_source_location();
    let file = location.source_file?;
    (!config::is_config_file(file.path())).then(|| owner.id.to_string())
}

pub(super) fn showing(window: &Rc<Component>) -> Showing {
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
pub(super) fn is_logic(window: &Rc<Component>) -> bool {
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
pub(super) fn is_library(component: &Rc<Component>) -> bool {
    component
        .root_element
        .borrow()
        .to_source_location()
        .source_file
        .is_some_and(|file| !config::is_config_file(file.path()))
}

/// The sides (top, bottom, left, right) an `anchors` binding sets, when it is a struct literal of
/// literal booleans; `None` for anything else.
pub(super) fn literal_anchors(expression: &Expression) -> Option<[bool; 4]> {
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

pub(super) fn is_timer(element: &ElementRc) -> bool {
    matches!(&element.borrow().base_type, ElementType::Builtin(builtin) if builtin.name == "Timer")
}

/// Whether the timer's `running` is true whatever happens: not bound, or bound to `true`.
pub(super) fn timer_runs_always(element: &ElementRc) -> bool {
    element.borrow().binding("running").is_none_or(|binding| {
        binding.two_way_bindings.is_empty()
            && matches!(
                binding.expression,
                Expression::BoolLiteral(true) | Expression::Invalid
            )
    })
}

/// Whether the timer's `triggered` handler assigns its own `running`: a one-shot timer.
pub(super) fn stops_itself(timer: &ElementRc) -> bool {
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
pub(super) fn animation_is_endless(animation: &ElementRc) -> bool {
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
pub(super) fn collect_assignments(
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
pub(super) fn depends_on_properties(expression: &Expression) -> bool {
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
pub(super) fn animate_statement(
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

/// Whether the expression is the number 0, through the casts the compiler puts around it.
pub(super) fn is_zero(expression: &Expression) -> bool {
    match expression {
        Expression::NumberLiteral(value, _) => *value == 0.0,
        Expression::Cast { from, .. } => is_zero(from),
        _ => false,
    }
}

pub(super) fn is_false(expression: &Expression) -> bool {
    match expression {
        Expression::BoolLiteral(value) => !*value,
        Expression::Cast { from, .. } => is_false(from),
        _ => false,
    }
}
