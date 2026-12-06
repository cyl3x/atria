//! The config as the rules read it: plain data, no compiler types. `tree.rs` builds it.

use std::collections::BTreeSet;
use std::iter::{once, successors};
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use atria_core::Place;
use atria_core::definition::{GlobalDef, PropertyId};
use atria_core::runtime::Tables;

pub(crate) struct Config<'d> {
    /// Every service's globals.
    pub(crate) globals: Vec<&'d GlobalDef>,
    pub(crate) tables: &'d Tables,
    pub(crate) files: Vec<File>,
    pub(crate) windows: Vec<Window>,
    /// Every component a window reaches, once, in the order they are first reached.
    pub(crate) components: Vec<Component>,
    /// The elements of those components, each component's in a row, a parent before its children.
    pub(crate) elements: Vec<Element>,
    /// One per timer element of the config's source.
    pub(crate) timers: Vec<Timer>,
    /// The activities some window places.
    pub(crate) placed: BTreeSet<&'static str>,
    /// The watched or rate-driven properties a `Logic` window reads or keeps read through a
    /// function call, which stay followed while every other window is hidden.
    pub(crate) followed: Vec<(&'d str, PropertyId)>,
    /// The bindings, as (element, property), that run again on every frame: those that read
    /// `animation-tick()`, a property of this set or a function that does.
    pub(crate) ticking: BTreeSet<(usize, String)>,
}

/// A place in one of the config's files, which `Files` indexes.
#[derive(Clone, Copy)]
pub(crate) struct At {
    pub(crate) file: usize,
    pub(crate) place: Place,
}

pub(crate) struct File {
    pub(crate) path: PathBuf,
    /// The config's own file, not the library's and not the generated root.
    pub(crate) config: bool,
    /// Empty unless `config`: the allow comments are read from it.
    pub(crate) text: String,
}

pub(crate) struct Window {
    pub(crate) component: usize,
    /// The root element of the component.
    pub(crate) root: usize,
    pub(crate) kind: WindowKind,
    pub(crate) showing: Showing,
    /// The first `anchors` binding up the chain when it is a literal; every side false when
    /// unbound; `None` when it is computed.
    pub(crate) anchors: Option<[bool; 4]>,
    /// Duplicates kept: a component under an `if` and outside one is reached twice.
    pub(crate) reached: Vec<Reached>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowKind {
    /// The library's `Logic`: it counts without a frame, and is the only place for servers and
    /// agents.
    Logic,
    /// The library's `LockWindow`.
    Lock,
    Other,
}

/// Whether a window can be hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Showing {
    /// `starts-hidden` is the constant `false`, or not set.
    Always,
    /// `starts-hidden` is anything else.
    Hides,
    /// The window has no `starts-hidden` (a lock window).
    Neither,
}

/// A component reached from a window, and whether it sits under an `if` or a `for` over a
/// condition at some use: what it holds may not exist.
pub(crate) struct Reached {
    pub(crate) component: usize,
    pub(crate) conditional: bool,
}

pub(crate) struct Component {
    pub(crate) name: String,
    /// Declared in the library, not in the config.
    pub(crate) library: bool,
    /// Its elements in `Config::elements`, the root first.
    pub(crate) elements: Range<usize>,
    /// The `component` keyword of its declaration, where an allow covers everything inside.
    pub(crate) declaration: Option<At>,
    /// The whole declaration, the comments before it included.
    pub(crate) extent: Option<At>,
    /// The public callbacks its root declares.
    pub(crate) callbacks: Vec<Callback>,
}

impl Component {
    pub(crate) fn root(&self) -> usize {
        self.elements.start
    }
}

pub(crate) struct Callback {
    pub(crate) name: String,
    /// The types of the arguments.
    pub(crate) args: Vec<String>,
    pub(crate) at: Option<At>,
}

pub(crate) struct Element {
    /// `None` for a component's root.
    pub(crate) parent: Option<usize>,
    pub(crate) children: Vec<usize>,
    pub(crate) base: Base,
    pub(crate) repeat: Option<Repeat>,
    pub(crate) at: Option<At>,
    /// The bindings in the tree's order, then `changed` handlers, states, `init` (on a root) and
    /// the model.
    pub(crate) codes: Vec<Code>,
    pub(crate) animations: Vec<Animate>,
    /// The private properties it declares, callbacks and functions apart.
    pub(crate) private: Vec<String>,
    /// A builtin `Timer`.
    pub(crate) timer: Option<TimerState>,
}

pub(crate) enum Base {
    Builtin(String),
    /// An index into `Config::components`.
    Component(usize),
    Other,
}

pub(crate) enum Repeat {
    If,
    For,
    ListView,
}

pub(crate) struct Code {
    pub(crate) kind: CodeKind,
    /// The property of a binding, a handler or a `changed` handler.
    pub(crate) name: String,
    /// The binding's place, else the element's.
    pub(crate) at: Option<At>,
    /// A binding's constant value.
    pub(crate) literal: Option<Literal>,
    /// A binding that is a `<=>`.
    pub(crate) two_way: bool,
    /// A model that is `min(<number literal>, …)`: the most rows it counts.
    pub(crate) bound: Option<f64>,
    /// Every reference to a library global inside, in visit order.
    pub(crate) uses: Vec<Use>,
    pub(crate) assigns: Vec<Assign>,
    pub(crate) timers: Vec<TimerCall>,
    /// The properties of the view's elements it reads, and those a binding is linked to.
    pub(crate) refs: Vec<Ref>,
    /// A binding, no `<=>`, that reads a property.
    pub(crate) follows: bool,
    /// It reads `animation-tick()`.
    pub(crate) ticks: bool,
    /// Every call of a function or callback of the config inside, in visit order.
    pub(crate) calls: Vec<Call>,
}

/// A call of a function or callback that the config declares.
pub(crate) struct Call {
    pub(crate) name: String,
    pub(crate) at: Option<At>,
    /// Declared `pure` (a callback: and implemented).
    pub(crate) pure: bool,
    /// What the call runs.
    pub(crate) callee: Option<Ref>,
    /// The properties and callees its arguments read.
    pub(crate) reads: Vec<Ref>,
    /// An argument reads `animation-tick()`.
    pub(crate) ticks: bool,
}

/// A property of one of the view's elements.
pub(crate) struct Ref {
    /// An index into `Config::elements`.
    pub(crate) element: usize,
    pub(crate) name: String,
    /// A `<=>` to it, not a read.
    pub(crate) linked: bool,
}

impl Ref {
    pub(crate) fn names(&self, element: usize, name: &str) -> bool {
        self.element == element && self.name == name
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeKind {
    Binding,
    /// A callback's handler.
    Handler,
    Changed,
    State,
    Init,
    Model,
}

/// A constant, through the casts the compiler puts around it.
pub(crate) enum Literal {
    Bool(bool),
    Number(f64),
    /// A duration in milliseconds.
    Millis(f64),
    String(String),
}

impl Literal {
    pub(crate) fn is_zero(&self) -> bool {
        matches!(self, Self::Number(value) | Self::Millis(value) if *value == 0.0)
    }

    pub(crate) fn is_false(&self) -> bool {
        matches!(self, Self::Bool(false))
    }

    /// A colour literal is its ARGB number: alpha below 1.
    pub(crate) fn is_translucent(&self) -> bool {
        matches!(self, Self::Number(argb) | Self::Millis(argb) if *argb < f64::from(0xff00_0000_u32))
    }

    pub(crate) fn duration(&self) -> Option<Duration> {
        match self {
            Self::Millis(millis) => Duration::try_from_secs_f64(*millis / 1000.0).ok(),
            _ => None,
        }
    }

    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }
}

/// A reference to a property, callback or function of a library global.
pub(crate) struct Use {
    pub(crate) global: String,
    pub(crate) name: String,
    pub(crate) kind: UseKind,
    pub(crate) args: Vec<Arg>,
    /// A call's place.
    pub(crate) at: Option<At>,
    /// For a `Lists` callback whose first argument is an array of a named struct.
    pub(crate) row: Option<Row>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UseKind {
    Read,
    Callback,
    Function,
}

pub(crate) struct Arg {
    /// The signature's name for it, empty past the signature.
    pub(crate) name: String,
    pub(crate) literal: Option<Literal>,
    /// The literal as the bridge passes it to a definition; `action-argument-refused` reads it.
    pub(crate) value: Option<atria_core::definition::Value>,
    /// The literal fields the conditions inside name; with a row only.
    pub(crate) fields: Vec<String>,
    /// The literal patterns of the `Lists.matches` conditions inside; with a row only.
    pub(crate) patterns: Vec<Pattern>,
}

pub(crate) struct Pattern {
    pub(crate) text: String,
    /// The `Lists.matches` call.
    pub(crate) at: Option<At>,
}

pub(crate) struct Row {
    pub(crate) name: String,
    /// In the struct's order.
    pub(crate) fields: Vec<String>,
}

pub(crate) struct Assign {
    /// The element whose property it assigns.
    pub(crate) target: Option<usize>,
    /// The property assigned.
    pub(crate) name: String,
    /// Properties of the target that an enclosing `if` tests as its whole condition.
    pub(crate) guards: Vec<String>,
    /// The assignment.
    pub(crate) at: Option<At>,
    /// The target's binding, which the assignment removes.
    pub(crate) removes: Option<Removed>,
}

pub(crate) struct Removed {
    /// The binding's own span, without a fallback.
    pub(crate) at: Option<At>,
    /// The binding follows what it depends on: not a callback, no `<=>`, and it reads a property.
    pub(crate) follows: bool,
}

pub(crate) struct Animate {
    pub(crate) property: String,
    pub(crate) at: Option<At>,
    /// The `animate` statement that names `property`.
    pub(crate) statement: Option<At>,
    /// The element's own property, not a transition's `animate frame.y` of another element.
    pub(crate) own: bool,
    pub(crate) endless: bool,
}

pub(crate) struct TimerState {
    /// `running` is true whatever happens: not bound, or bound to `true`.
    pub(crate) always: bool,
    /// Its `triggered` handler assigns its own `running`: a one-shot timer.
    pub(crate) stops_itself: bool,
}

pub(crate) struct Timer {
    /// `running` in the config's source: whether it is the constant `false`.
    pub(crate) written: Option<bool>,
    /// A `running <=>`.
    pub(crate) two_way: bool,
}

pub(crate) struct TimerCall {
    /// An index into `Config::timers`.
    pub(crate) timer: usize,
    pub(crate) kind: TimerKind,
    /// A restart's own place.
    pub(crate) at: Option<At>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimerKind {
    Start,
    Stop,
    Restart,
}

impl Element {
    fn of_kinds<'a>(&'a self, kinds: &'a [CodeKind]) -> impl Iterator<Item = &'a Code> {
        self.codes.iter().filter(|code| kinds.contains(&code.kind))
    }

    /// The code that runs once when something happens.
    pub(crate) fn handlers(&self) -> impl Iterator<Item = &Code> {
        self.of_kinds(&[CodeKind::Handler, CodeKind::Changed, CodeKind::Init])
    }

    /// The code a property can depend on.
    pub(crate) fn dependencies(&self) -> impl Iterator<Item = &Code> {
        self.of_kinds(&[CodeKind::Binding, CodeKind::State])
    }

    pub(crate) fn bindings(&self) -> impl Iterator<Item = &Code> {
        self.of_kinds(&[CodeKind::Binding, CodeKind::Handler])
    }

    pub(crate) fn model(&self) -> Option<&Code> {
        self.of_kinds(&[CodeKind::Model]).next()
    }

    pub(crate) fn binding(&self, name: &str) -> Option<&Code> {
        self.bindings().find(|code| code.name == name)
    }
}

impl<'d> Config<'d> {
    pub(crate) fn component(&self, index: usize) -> Option<&Component> {
        self.components.get(index)
    }

    pub(crate) fn element(&self, index: usize) -> Option<&Element> {
        self.elements.get(index)
    }

    /// The elements of `component`.
    pub(crate) fn elements_of(&self, component: usize) -> &[Element] {
        self.components
            .get(component)
            .and_then(|component| self.elements.get(component.elements.clone()))
            .unwrap_or_default()
    }

    /// The service global called `name`.
    pub(crate) fn global(&self, name: &str) -> Option<&'d GlobalDef> {
        self.globals
            .iter()
            .copied()
            .find(|global| global.name == name)
    }

    pub(crate) fn window_name(&self, window: &Window) -> &str {
        self.component(window.component)
            .map_or("", |component| &component.name)
    }

    fn base_of(&self, element: usize) -> Option<usize> {
        match self.element(element)?.base {
            Base::Component(component) => Some(component),
            _ => None,
        }
    }

    /// The components `element` inherits: its base, then that component's base.
    pub(crate) fn bases(&self, element: usize) -> impl Iterator<Item = &Component> {
        successors(self.base_of(element), |component| {
            self.base_of(self.component(*component)?.root())
        })
        .filter_map(|component| self.component(component))
    }

    /// `element`, then the root of each component it inherits.
    pub(crate) fn chain(&self, element: usize) -> impl Iterator<Item = usize> {
        once(element).chain(self.bases(element).map(Component::root))
    }

    /// The first binding of `name` in the window's root or the components it inherits.
    pub(crate) fn window_binding(&self, window: &Window, name: &str) -> Option<&Code> {
        self.chain(window.root)
            .find_map(|element| self.element(element)?.binding(name))
    }

    /// `element` and the elements around it up to its component's root.
    pub(crate) fn ancestors(&self, element: usize) -> impl Iterator<Item = &Element> {
        successors(Some(element), |element| self.element(*element)?.parent)
            .filter_map(|element| self.element(element))
    }

    /// Whether `element` is a layout, or inherits one.
    pub(crate) fn is_layout(&self, element: usize) -> bool {
        match self.element(element).map(|element| &element.base) {
            Some(Base::Builtin(name)) => matches!(
                name.as_str(),
                "HorizontalLayout" | "VerticalLayout" | "GridLayout"
            ),
            Some(Base::Component(component)) => self
                .component(*component)
                .is_some_and(|component| self.is_layout(component.root())),
            _ => false,
        }
    }

    /// Whether `element` is a layout or holds one, in its children or in the components they are
    /// of.
    pub(crate) fn holds_layout(&self, element: usize) -> bool {
        self.is_layout(element)
            || self.element(element).is_some_and(|element| {
                element.children.iter().any(|&child| {
                    self.holds_layout(child)
                        || matches!(
                            self.element(child).map(|child| &child.base),
                            Some(Base::Component(base))
                                if (self.component(*base))
                                    .is_some_and(|base| base.elements.clone().any(|inner| self.is_layout(inner)))
                        )
                })
            })
    }

    /// Whether a change of `element`'s size reaches a layout: it sits in one, or it is or holds
    /// one.
    pub(crate) fn reaches_layout(&self, element: usize) -> bool {
        self.element(element)
            .and_then(|element| element.parent)
            .is_some_and(|parent| self.is_layout(parent))
            || self.holds_layout(element)
    }

    /// Whether `component` assigns its root's `name` itself: in its own code, or through a `<=>`
    /// from the root to an element it assigns or whose own component does (std `Slider` →
    /// `base.value`). Guards are read up the chain of `at`, the instance.
    pub(crate) fn assigns_itself(&self, component: &Component, at: usize, name: &str) -> bool {
        let root = component.root();
        self.assigned(component, root, name, at)
            || self
                .element(root)
                .and_then(|root| root.binding(name))
                .into_iter()
                .flat_map(|binding| binding.refs.iter().filter(|link| link.linked))
                .filter(|link| component.elements.contains(&link.element))
                .any(|link| {
                    self.assigned(component, link.element, &link.name, link.element)
                        || self
                            .bases(link.element)
                            .any(|base| self.assigns_itself(base, link.element, &link.name))
                })
    }

    /// An assignment in `component` to `target`'s `name` whose guards can hold at `at`, outside a
    /// root handler that `at` replaces with its own (`init` runs both).
    fn assigned(&self, component: &Component, target: usize, name: &str, at: usize) -> bool {
        let root = component.root();
        component
            .elements
            .clone()
            .filter_map(|index| Some((index, self.element(index)?)))
            .flat_map(|(index, element)| element.codes.iter().map(move |code| (index, code)))
            .filter(|(index, code)| {
                let replaced = *index == root
                    && code.kind == CodeKind::Handler
                    && self.chain(at).take_while(|&each| each != root).any(|each| {
                        self.element(each)
                            .is_some_and(|element| element.binding(&code.name).is_some())
                    });
                !replaced
            })
            .flat_map(|(_, code)| &code.assigns)
            .any(|assign| {
                assign.target == Some(target)
                    && assign.name == name
                    && assign.guards.iter().all(|guard| self.can_hold(at, guard))
            })
    }

    /// Whether the bool `name` can be true at the instance `at`: its first binding up the chain is
    /// not the literal `false`, and there is one (a `bool` starts `false`).
    fn can_hold(&self, at: usize, name: &str) -> bool {
        self.chain(at)
            .find_map(|each| self.element(each)?.binding(name))
            .is_some_and(|code| !code.literal.as_ref().is_some_and(Literal::is_false))
    }

    /// The activity `element` is an instance of, with whether it is placed only in `Logic`
    /// windows.
    pub(crate) fn activity_of(&self, element: &Element) -> Option<(&'static str, bool)> {
        let Base::Component(base) = element.base else {
            return None;
        };
        let base = self.component(base)?;
        if !base.library {
            return None;
        }
        let activity = self.tables.element(&base.name)?;
        Some((activity.name, activity.logic_only))
    }

    /// The watched or rate-driven property `used` reads, or asks at a rate: its global and id.
    pub(crate) fn read_of(&self, used: &Use) -> Option<(&'d GlobalDef, PropertyId)> {
        let global = self.global(&used.global)?;
        let id = global
            .properties
            .iter()
            .find(|property| property.name == used.name)
            .and_then(|property| property.read)
            .map(|read| read.property)
            .or_else(|| {
                let ask = global.rates.iter().find(|ask| ask.name == used.name)?;
                Some(ask.property)
            })?;
        Some((global, id))
    }

    /// The properties a call of `used` keeps read, as its definition declares.
    fn function_reads(&self, used: &Use) -> impl Iterator<Item = (&'d GlobalDef, PropertyId)> {
        let global = self.global(&used.global);
        let function = global.and_then(|global| {
            global
                .functions
                .iter()
                .find(|function| function.name == used.name)
        });
        global.into_iter().flat_map(move |global| {
            function
                .into_iter()
                .flat_map(|function| function.reads)
                .map(move |&id| (global, id))
        })
    }

    pub(crate) fn is_ticking(&self, element: usize, name: &str) -> bool {
        self.ticking.contains(&(element, name.to_owned()))
    }

    /// The bindings that run on every frame: the closure of the reads of `animation-tick()`.
    fn tick_closure(&self) -> BTreeSet<(usize, String)> {
        let bindings = || {
            self.elements
                .iter()
                .enumerate()
                .flat_map(|(index, element)| {
                    (element.codes.iter())
                        .filter(|code| code.kind == CodeKind::Binding)
                        .map(move |code| (index, code))
                })
        };
        let mut ticking: BTreeSet<(usize, String)> = bindings()
            .filter(|(_, code)| code.ticks)
            .map(|(index, code)| (index, code.name.clone()))
            .collect();
        loop {
            let before = ticking.len();
            for (index, code) in bindings() {
                let reads = (code.refs.iter())
                    .chain(code.calls.iter().filter_map(|call| call.callee.as_ref()))
                    .any(|read| ticking.contains(&(read.element, read.name.clone())));
                if reads {
                    ticking.insert((index, code.name.clone()));
                }
            }
            if ticking.len() == before {
                return ticking;
            }
        }
    }

    /// Fills `Window::kind`, `placed`, `followed` and `ticking` from the rest.
    pub(crate) fn index(&mut self) {
        self.ticking = self.tick_closure();
        let kinds: Vec<WindowKind> = self
            .windows
            .iter()
            .map(|window| {
                let root = window.root;
                let inherits = |name: &str| {
                    self.bases(root)
                        .any(|base| base.library && base.name == name)
                };
                if inherits("Logic") {
                    WindowKind::Logic
                } else if inherits("LockWindow") {
                    WindowKind::Lock
                } else {
                    WindowKind::Other
                }
            })
            .collect();
        for (window, kind) in self.windows.iter_mut().zip(kinds) {
            window.kind = kind;
        }
        self.placed = self
            .elements
            .iter()
            .filter_map(|element| self.activity_of(element).map(|(name, _)| name))
            .collect();
        self.followed = self
            .windows
            .iter()
            .filter(|window| window.kind == WindowKind::Logic)
            .flat_map(|window| &window.reached)
            .flat_map(|reached| self.elements_of(reached.component))
            .flat_map(|element| &element.codes)
            .flat_map(|code| &code.uses)
            .flat_map(|used| {
                self.read_of(used)
                    .into_iter()
                    .chain(self.function_reads(used))
            })
            .map(|(global, id)| (global.name, id))
            .collect();
    }
}
