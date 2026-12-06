//! The adapter from the compiler's object tree to the view, and the helpers that read the tree.
//! It is the only file that imports the compiler's types, which a Slint upgrade may change:
//! `object_tree`'s `Document`, `Component`, `Element`, `BindingExpression` and
//! `PropertyAnimation`; `expression_tree`'s `Expression`, `Callable`, `TwoWayBinding` and
//! `NamedReference`; `diagnostics`' `SourceLocation`; and `parser`'s
//! `syntax_nodes::PropertyAnimation`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    rc::Rc,
};

use i_slint_compiler::{
    builtin_functions::BuiltinFunction,
    diagnostics::{SourceFile, SourceLocation, Spanned},
    element_type::{ElementType, PropertyLookupMode},
    expression_tree::{BindingExpression, Callable, Expression, TwoWayBinding},
    expression_types::{MinMaxOp, Unit},
    langtype::{StructName, Type},
    namedreference::NamedReference,
    native_class::PropertyVisibility,
    object_tree::{Component, ElementRc, PropertyAnimation},
    parser::{SyntaxKind, SyntaxNode, syntax_nodes},
    source_path::SourcePath,
};

use atria_core::definition::GlobalDef;
use atria_core::runtime::Tables;

use super::view::{
    Animate, Arg, Assign, At, Base, Call, Callback, Code, CodeKind, Component as ViewComponent,
    Config, Element, File, Literal, Pattern, Reached, Ref, Removed, Repeat, Row, Showing, Timer,
    TimerCall, TimerKind, TimerState, Use, UseKind, Window, WindowKind,
};
use crate::config::{self, Resolved};

/// [`Reached`] before the components have indexes.
struct Reach {
    component: Rc<Component>,
    conditional: bool,
}

/// The files the places point into, indexed in the order they are first met.
struct Places {
    root: SourcePath,
    files: Vec<File>,
    paths: Vec<SourcePath>,
}

impl Places {
    fn new(root: &SourcePath) -> Self {
        Self {
            root: root.clone(),
            files: Vec::new(),
            paths: Vec::new(),
        }
    }

    /// `None` without a file or a native path.
    fn at(&mut self, location: &SourceLocation) -> Option<At> {
        let file = self.file(location.source_file.as_ref()?)?;
        Some(At {
            file,
            place: config::place(location)?,
        })
    }

    /// A place of no extent, at byte `offset` of `file`.
    fn at_offset(&mut self, file: &SourceFile, offset: usize) -> Option<At> {
        Some(At {
            file: self.file(file)?,
            place: config::place_in(file, offset, offset),
        })
    }

    fn file(&mut self, file: &SourceFile) -> Option<usize> {
        let path = file.path();
        if let Some(index) = self.paths.iter().position(|known| known == path) {
            return Some(index);
        }
        let native = path.as_native_path()?;
        let config = config::is_config_file(path) && *path != self.root;
        let index = self.paths.len();
        self.paths.push(path.clone());
        self.files.push(File {
            path: native.to_owned(),
            config,
            text: if config {
                file.source().unwrap_or_default().to_owned()
            } else {
                String::new()
            },
        });
        Some(index)
    }

    /// The `component` declaration the component's root is written in.
    fn node(root: &ElementRc) -> Option<SyntaxNode> {
        let borrowed = root.borrow();
        let debug = borrowed.debug.first()?;
        let mut node = Some((*debug.node).clone());
        while let Some(each) = node {
            if each.kind() == SyntaxKind::Component {
                return Some(each);
            }
            node = each.parent();
        }
        None
    }

    /// The `component` keyword of the declaration: a comment there silences a rule for everything
    /// inside the component.
    fn declaration(&mut self, root: &ElementRc) -> Option<At> {
        let node = Self::node(root)?;
        // the keyword's line: the node's own start may include the comments before it
        let start = node.child_token(SyntaxKind::Identifier).map_or_else(
            || node.text_range().start(),
            |keyword| keyword.text_range().start(),
        );
        self.at_offset(&node.source_file, usize::from(start))
    }

    /// The whole declaration, comments before it included.
    fn extent(&mut self, root: &ElementRc) -> Option<At> {
        let node = Self::node(root)?;
        let range = node.text_range();
        Some(At {
            file: self.file(&node.source_file)?,
            place: config::place_in(
                &node.source_file,
                usize::from(range.start()),
                usize::from(range.end()),
            ),
        })
    }
}

/// The view of the resolved config, or `None` when the compile has no root.
pub(super) fn view<'d>(
    resolved: &Resolved,
    globals: Vec<&'d GlobalDef>,
    tables: &'d Tables,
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

    let Layout {
        all,
        ranges,
        indexes,
    } = lay_out(&components);

    let mut builder = Builder {
        places: Places::new(resolved.root_path()),
        indexes,
        timers: Vec::new(),
        timer_keys: BTreeMap::new(),
    };
    let mut view_components = Vec::new();
    for (component, range) in components.iter().zip(ranges) {
        let library = is_library(component);
        let (callbacks, declaration, extent) = if library {
            (Vec::new(), None, None)
        } else {
            (
                builder.callbacks(component),
                builder.places.declaration(&component.root_element),
                builder.places.extent(&component.root_element),
            )
        };
        view_components.push(ViewComponent {
            name: component.id.to_string(),
            library,
            elements: range,
            declaration,
            extent,
            callbacks,
        });
    }
    let mut elements = Vec::new();
    for (parent, element) in &all {
        elements.push(builder.element(*parent, element, &components));
    }
    let windows = roots
        .iter()
        .zip(&reaches)
        .filter_map(|(window, reached)| {
            let component = position(window)?;
            Some(Window {
                component,
                root: view_components.get(component)?.root(),
                kind: WindowKind::Other,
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
        files: builder.places.files,
        windows,
        components: view_components,
        elements,
        timers: builder.timers,
        placed: BTreeSet::new(),
        followed: Vec::new(),
        ticking: BTreeSet::new(),
    };
    config.index();
    Some(config)
}

/// Each component's elements in a row, a parent before its children.
struct Layout {
    /// Each element with its parent's index.
    all: Vec<(Option<usize>, ElementRc)>,
    /// Each component's elements in `all`.
    ranges: Vec<Range<usize>>,
    /// An element's address to its index.
    indexes: HashMap<usize, usize>,
}

fn lay_out(components: &[Rc<Component>]) -> Layout {
    let mut layout = Layout {
        all: Vec::new(),
        ranges: Vec::new(),
        indexes: HashMap::new(),
    };
    for component in components {
        let start = layout.all.len();
        let mut pending = vec![(Rc::clone(&component.root_element), None)];
        while let Some((element, parent)) = pending.pop() {
            let at = layout.all.len();
            pending.extend(
                element
                    .borrow()
                    .children
                    .iter()
                    .rev()
                    .map(|child| (Rc::clone(child), Some(at))),
            );
            layout.indexes.insert(Rc::as_ptr(&element).addr(), at);
            layout.all.push((parent, element));
        }
        layout.ranges.push(start..layout.all.len());
    }
    layout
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
        Expression::UnaryOp { sub, op: '-' } => match literal(sub)? {
            Literal::Number(value) => Some(Literal::Number(-value)),
            Literal::Millis(value) => Some(Literal::Millis(-value)),
            Literal::Bool(_) | Literal::String(_) => None,
        },
        _ => None,
    }
}

/// The literal `n` of a number expression `min(n, …)`, in either order.
fn count_bound(expression: &Expression) -> Option<f64> {
    match expression {
        Expression::Cast { from, .. } => count_bound(from),
        Expression::MinMax {
            op: MinMaxOp::Min,
            lhs,
            rhs,
            ..
        } => match (literal(lhs), literal(rhs)) {
            (Some(Literal::Number(bound)), None) | (None, Some(Literal::Number(bound))) => {
                Some(bound)
            }
            (Some(Literal::Number(left)), Some(Literal::Number(right))) => Some(left.min(right)),
            _ => None,
        },
        _ => None,
    }
}

/// The value the bridge passes a definition for the constant `literal`, converted as it is.
fn bridged(literal: &Literal) -> Option<atria_core::definition::Value> {
    use slint_interpreter::Value;
    crate::services::convert::from_slint(&match literal {
        Literal::Bool(value) => Value::Bool(*value),
        Literal::Number(value) | Literal::Millis(value) => Value::Number(*value),
        Literal::String(text) => Value::String(text.as_str().into()),
    })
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

/// Each assignment in `expression`, with the properties of its target that an `if` around it
/// tests as its whole condition (`if root.checkable { … }`).
fn assignments_in(
    expression: &Expression,
    guards: &mut Vec<NamedReference>,
    found: &mut Vec<(NamedReference, Option<SourceLocation>, Vec<String>)>,
) {
    if let Some((target, node)) = assignment(expression) {
        let tested = guards
            .iter()
            .filter(|guard| Rc::ptr_eq(&guard.element(), &target.element()))
            .map(|guard| guard.name().to_string())
            .collect();
        found.push((target, node, tested));
    }
    if let Expression::Condition {
        condition,
        true_expr,
        false_expr,
        ..
    } = expression
        && let Expression::PropertyReference(guard) = &**condition
    {
        guards.push(guard.clone());
        assignments_in(true_expr, guards, found);
        guards.pop();
        assignments_in(false_expr, guards, found);
        return;
    }
    expression.visit(|inner| assignments_in(inner, guards, found));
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
    fn callbacks(&mut self, component: &Rc<Component>) -> Vec<Callback> {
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
            callbacks.push(Callback {
                name: name.to_string(),
                args: signature.args.iter().map(ToString::to_string).collect(),
                at: self.places.at(&location),
            });
        }
        callbacks
    }

    fn element(
        &mut self,
        parent: Option<usize>,
        element: &ElementRc,
        components: &[Rc<Component>],
    ) -> Element {
        let at = self.places.at(&element_location(element));
        let (codes, animations) = self.code(element, at);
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
            codes,
            animations,
            private: borrowed
                .property_declarations
                .iter()
                .filter(|(_, declaration)| {
                    declaration.visibility == PropertyVisibility::Private
                        && !matches!(
                            declaration.property_type,
                            Type::Callback(_) | Type::Function(_)
                        )
                })
                .map(|(name, _)| name.to_string())
                .collect(),
            timer: is_timer(element).then(|| TimerState {
                always: timer_runs_always(element),
                stops_itself: stops_itself(element),
            }),
        }
    }

    /// The element's code, and the animations of its bindings, then of its transitions.
    fn code(&mut self, handle: &ElementRc, element_at: Option<At>) -> (Vec<Code>, Vec<Animate>) {
        let mut codes = Vec::new();
        let mut animations = Vec::new();
        for_each_code(handle, |kind, name, location, expression, binding| {
            let at = if binding.is_some() {
                self.places.at(location)
            } else {
                element_at
            };
            if let Some(binding) = binding
                && let Some(PropertyAnimation::Static(animation)) = &binding.animation
            {
                let statements = handle
                    .borrow()
                    .debug
                    .iter()
                    .flat_map(|debug| debug.node.PropertyAnimation())
                    .collect();
                let statement = animate_statement(statements, name)
                    .and_then(|statement| self.places.at(&statement));
                animations.push(Animate {
                    property: name.to_owned(),
                    at,
                    statement,
                    own: true,
                    endless: animation_is_endless(animation),
                });
            }
            let (literal, two_way) = match binding {
                Some(binding) if kind == CodeKind::Binding => (
                    literal(&binding.expression),
                    !binding.two_way_bindings.is_empty(),
                ),
                _ => (None, false),
            };
            let mut code =
                self.expression(kind, name.to_owned(), at, expression, (literal, two_way));
            if let Some(binding) = binding {
                for link in &binding.two_way_bindings {
                    if let TwoWayBinding::Property { property, .. } = link
                        && let Some(reference) = self.reference_to(property, true)
                    {
                        code.refs.push(reference);
                    }
                }
                code.follows = kind == CodeKind::Binding
                    && binding.two_way_bindings.is_empty()
                    && depends_on_properties(&binding.expression);
            }
            codes.push(code);
        });
        for transition in &handle.borrow().transitions {
            for (target, location, animation) in &transition.property_animations {
                let name = target.name();
                let statement =
                    animate_statement(transition.node.PropertyAnimation().collect(), name)
                        .and_then(|statement| self.places.at(&statement));
                animations.push(Animate {
                    property: name.to_string(),
                    at: self.places.at(location),
                    statement,
                    own: Rc::ptr_eq(&target.element(), handle),
                    endless: animation_is_endless(animation),
                });
            }
        }
        (codes, animations)
    }

    /// What an expression, and each one inside it, uses, assigns and does to a timer. Where the
    /// compiler kept no place for a call, an assignment or a restart, it is the code's.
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
        let mut refs = Vec::new();
        let mut calls = Vec::new();
        let mut ticks = false;
        let mut assignments = Vec::new();
        assignments_in(expression, &mut Vec::new(), &mut assignments);
        for (target, node, guards) in assignments {
            assigns.push(self.assign(&target, node.as_ref(), at, guards));
        }
        expression.visit_recursive(&mut |inner| {
            ticks |= reads_tick(inner);
            if let Some(call) = self.call(inner, at) {
                calls.push(call);
            }
            if let Expression::PropertyReference(target) = inner
                && let Some(reference) = self.reference_to(target, false)
            {
                refs.push(reference);
            }
            if let Some(target) = reference(inner)
                && let Some(global) = library_global(target)
            {
                uses.push(self.used(inner, target, global, at));
            }
            if let Some((timer, kind, location)) = timer_call(inner)
                && let Some(call) = self.timer_call(&timer, kind, location.as_ref(), at)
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
            bound: (kind == CodeKind::Model)
                .then(|| count_bound(expression))
                .flatten(),
            uses,
            assigns,
            timers,
            refs,
            follows: false,
            ticks,
            calls,
        }
    }

    /// `inner` as a call of a function or callback the config declares.
    fn call(&mut self, inner: &Expression, code_at: Option<At>) -> Option<Call> {
        let Expression::FunctionCall {
            function: function @ (Callable::Function(target) | Callable::Callback(target)),
            arguments,
            source_location,
        } = inner
        else {
            return None;
        };
        if library_global(target).is_some() {
            return None;
        }
        let owner = target.element();
        let declared = owner
            .borrow()
            .lookup_property(target.name(), PropertyLookupMode::InternalName)
            .declared_pure
            == Some(true);
        let implemented = matches!(function, Callable::Function(_))
            || owner.borrow().binding(target.name()).is_some();
        let mut reads = Vec::new();
        let mut ticks = false;
        for argument in arguments {
            argument.visit_recursive(&mut |each| {
                ticks |= reads_tick(each);
                if let Some(read) = reference(each).and_then(|read| self.reference_to(read, false))
                {
                    reads.push(read);
                }
            });
        }
        Some(Call {
            name: target.name().to_string(),
            at: self.place_or(source_location.as_ref(), code_at),
            pure: declared && implemented,
            callee: self.reference_to(target, false),
            reads,
            ticks,
        })
    }

    /// `target` as a property of one of the view's elements.
    fn reference_to(&self, target: &NamedReference, linked: bool) -> Option<Ref> {
        let element = *self.indexes.get(&Rc::as_ptr(&target.element()).addr())?;
        Some(Ref {
            element,
            name: target.name().to_string(),
            linked,
        })
    }

    fn used(
        &mut self,
        inner: &Expression,
        target: &NamedReference,
        global: String,
        code_at: Option<At>,
    ) -> Use {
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
        let row = signature
            .as_ref()
            .filter(|_| callback && global == "Lists")
            .and_then(|signature| {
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
            });
        let args = arguments
            .iter()
            .enumerate()
            .map(|(index, argument)| {
                let name = signature
                    .as_ref()
                    .and_then(|signature| signature.arg_names.get(index))
                    .map_or_else(String::new, ToString::to_string);
                let mut fields = Vec::new();
                let mut patterns = Vec::new();
                if row.is_some() && name == "conditions" {
                    argument.visit_recursive(&mut |inner| {
                        fields.extend(condition_field(inner));
                        patterns.extend(condition_pattern(inner));
                    });
                }
                Arg {
                    literal: literal(argument),
                    value: literal(argument).and_then(|literal| bridged(&literal)),
                    name,
                    fields,
                    patterns: patterns
                        .into_iter()
                        .map(|(text, location)| Pattern {
                            text,
                            at: self.place_or(location.as_ref(), code_at),
                        })
                        .collect(),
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
            at: self.place_or(source_location.as_ref(), code_at),
            row,
        }
    }

    /// The place of `location`, or `fallback` where the compiler kept none.
    fn place_or(&mut self, location: Option<&SourceLocation>, fallback: Option<At>) -> Option<At> {
        location.map_or(fallback, |location| self.places.at(location))
    }

    fn assign(
        &mut self,
        target: &NamedReference,
        node: Option<&SourceLocation>,
        code_at: Option<At>,
        guards: Vec<String>,
    ) -> Assign {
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
            target: self
                .indexes
                .get(&Rc::as_ptr(&target.element()).addr())
                .copied(),
            name: target.name().to_string(),
            guards,
            at: self.place_or(node, code_at),
            removes,
        }
    }

    fn timer_call(
        &mut self,
        timer: &ElementRc,
        kind: TimerKind,
        location: Option<&SourceLocation>,
        code_at: Option<At>,
    ) -> Option<TimerCall> {
        let key = element_key(timer)?;
        let index = if let Some(index) = self.timer_keys.get(&key) {
            *index
        } else {
            let (written, two_way) = timer_running(timer)?;
            let index = self.timers.len();
            self.timers.push(Timer { written, two_way });
            self.timer_keys.insert(key, index);
            index
        };
        Some(TimerCall {
            timer: index,
            kind,
            at: self.place_or(location, code_at),
        })
    }
}

/// Calls `visit` with each piece of an element's code: its kind, the property, where it stands
/// (the element's, where the code has no place of its own), the expression, and the binding for
/// a binding or a handler. The order is the view's: bindings, `changed` handlers, states,
/// `init` code on a component's root, and the model.
fn for_each_code(
    handle: &ElementRc,
    mut visit: impl FnMut(CodeKind, &str, &SourceLocation, &Expression, Option<&BindingExpression>),
) {
    let at = element_location(handle);
    let element = handle.borrow();
    for (name, binding) in element.bindings_including_synthetic() {
        let binding = binding.borrow();
        let location = binding.span.clone().unwrap_or_else(|| at.clone());
        let handler = matches!(
            element
                .lookup_property(name, PropertyLookupMode::InternalName)
                .property_type,
            Type::Callback(_)
        );
        let kind = if handler {
            CodeKind::Handler
        } else {
            CodeKind::Binding
        };
        visit(kind, name, &location, &binding.expression, Some(&*binding));
    }
    for (name, expressions) in &element.change_callbacks {
        for expression in expressions.borrow().iter() {
            visit(CodeKind::Changed, name.as_str(), &at, expression, None);
        }
    }
    for state in &element.states {
        let conditions = state.condition.iter();
        let changes = state
            .property_changes
            .iter()
            .map(|(_, expression, _)| expression);
        for expression in conditions.chain(changes) {
            visit(CodeKind::State, "", &at, expression, None);
        }
    }
    if let Some(component) = element.enclosing_component.upgrade()
        && Rc::ptr_eq(&component.root_element, handle)
    {
        for expression in component.init_code.borrow().iter() {
            visit(CodeKind::Init, "", &at, expression, None);
        }
    }
    if let Some(repeated) = &element.repeated {
        visit(CodeKind::Model, "", &at, &repeated.model, None);
    }
}

/// The timer `expression` starts, stops, restarts or assigns `running`, and how. An assignment of
/// anything but `false` counts as a start.
fn timer_call(expression: &Expression) -> Option<(ElementRc, TimerKind, Option<SourceLocation>)> {
    match expression {
        Expression::FunctionCall {
            function: Callable::Builtin(function),
            arguments,
            source_location,
        } => {
            let kind = match function {
                BuiltinFunction::StartTimer => TimerKind::Start,
                BuiltinFunction::StopTimer => TimerKind::Stop,
                BuiltinFunction::RestartTimer => TimerKind::Restart,
                _ => return None,
            };
            match arguments.first() {
                Some(Expression::ElementReference(timer)) => {
                    Some((timer.upgrade()?, kind, source_location.clone()))
                }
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
            let kind = if matches!(**rhs, Expression::BoolLiteral(false)) {
                TimerKind::Stop
            } else {
                TimerKind::Start
            };
            Some((target.element(), kind, None))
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

/// The components `window` reaches: itself, those its elements are of, and the globals its
/// expressions name, each with whether some use of it sits under a condition.
fn reach(window: &Rc<Component>) -> Vec<Reach> {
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
            for_each_code(&element, |_, _, _, expression, _| {
                expression.visit_recursive(&mut |inner| {
                    if let Some(target) = reference(inner)
                        && let Some(owner) = target.element().borrow().enclosing_component.upgrade()
                        && owner.is_global()
                    {
                        pending.push((owner, false));
                    }
                });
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
fn elements(component: &Component) -> Vec<ElementRc> {
    let mut all = Vec::new();
    let mut pending = vec![Rc::clone(&component.root_element)];
    while let Some(element) = pending.pop() {
        pending.extend(element.borrow().children.iter().rev().map(Rc::clone));
        all.push(element);
    }
    all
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

fn element_location(element: &ElementRc) -> SourceLocation {
    element.borrow().to_source_location()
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
            .then(|| literal(arguments.first()?)?.text().map(str::to_owned))
            .flatten()
        }
        Expression::Struct { values, .. } => {
            literal(values.get("field")?)?.text().map(str::to_owned)
        }
        _ => None,
    }
}

/// The literal pattern of a `Lists.matches(…)` call, with the call's place.
fn condition_pattern(expression: &Expression) -> Option<(String, Option<SourceLocation>)> {
    let Expression::FunctionCall {
        function: Callable::Function(target),
        arguments,
        source_location,
    } = expression
    else {
        return None;
    };
    if target.name() != "matches" || library_global(target).as_deref() != Some("Lists") {
        return None;
    }
    let pattern = literal(arguments.get(1)?)?.text()?.to_owned();
    Some((pattern, source_location.clone()))
}

/// Whether `expression` is a call of `animation-tick()`.
fn reads_tick(expression: &Expression) -> bool {
    matches!(
        expression,
        Expression::FunctionCall {
            function: Callable::Builtin(BuiltinFunction::AnimationTick),
            ..
        }
    )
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
