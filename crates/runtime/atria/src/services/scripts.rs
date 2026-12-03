//! Script globals: a global the config declares with an `out property <[string]> script` is
//! filled by that program ([`program`]). Its JSON lines fill the global's `in` and `in-out`
//! properties by name (one the config binds to an expression keeps its binding). The program
//! hears which of those properties counting windows read as a `reads` line, the callbacks of the
//! global as `call` lines, and the pure callbacks a binding calls as `ask` lines, which it answers.
//! A rate ask, `<property>-every(interval)`, is answered with the property's value at once and
//! reaches the program as the rate in the `reads` line.
//!
//! **Demand:** the rule of every service. The program runs while a counting window reads one of
//! the global's properties, asks its rate or calls one of its asks, and stops when none does; a
//! changed `script` or `script-interval` restarts it. A property the global's `script` is built
//! on is no read: the runtime reads `script` itself. Each window's [`Use`] counts its reads and
//! calls, which are joined over the counting windows.
//!
//! [`declare`] reads what a compiled config says of its script globals and what is wrong with it;
//! [`Scripts`] holds a binding for each, which the windows meet.

pub(crate) mod program;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::pin::{Pin, pin};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use atria_core::actor::{Demand, SnapshotOf};
use atria_core::definition::{PropertyId, RateAskDef};
use atria_core::runtime::{Mailbox, ServiceHandle};
use atria_core::{Availability, Diagnostic, UnavailableReason};
use atria_ipc as ipc;
use i_slint_compiler::{
    langtype::{Function, Type},
    native_class::PropertyVisibility,
};
use i_slint_core::Property;
use i_slint_core::properties::{ChangeTracker, PropertyTracker};
use serde_json::{Map, Value as Json};
use slint::{ComponentHandle as _, Model as _};
use slint_interpreter::{ComponentDefinition, ComponentInstance, Value, default_value_for_type};
use tokio::sync::{oneshot, watch};
use tracing::{debug, error, info, warn};

use super::hold::{ACTION_BOUND, After};
use super::linked::Linked;
use super::{Counts, Read, Tell, Use, convert, live, rate_handler, waiting_for};
use crate::bridge::{from_toml, same_name};
use crate::commands::{Command, Commands};
use program::{Call, Program, ScriptQuery, ScriptReads, Spec};

/// Globals the config declares that are never script globals: the runtime fills them itself.
pub(crate) const CONFIG_GLOBALS: [&str; 3] = ["State", "Saved", "Settings"];

/// A script global as a config declares it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Declaration {
    global: &'static str,
    /// The `in` and `in-out` properties the program's lines fill.
    fillable: Vec<Fillable>,
    /// The `available` and `availability` properties, when declared.
    available: Option<&'static str>,
    availability: Option<&'static str>,
    /// The callbacks without a return value, which reach the program.
    callbacks: Vec<String>,
    /// The pure callbacks, which the program answers.
    queries: Vec<AskDecl>,
    /// The rate asks, `<property>-every(interval)`, which the runtime answers.
    rates: Vec<RateDecl>,
}

/// A rate ask of a script global: the value of a fillable property, read at the asked interval.
#[derive(Debug, Clone, PartialEq)]
struct RateDecl {
    name: &'static str,
    property: &'static str,
}

/// A pure callback of a script global: an ask the program answers.
#[derive(Clone, PartialEq)]
struct AskDecl {
    name: &'static str,
    /// The type the answer is converted to.
    returns: Type,
}

impl std::fmt::Debug for AskDecl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AskDecl")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq)]
struct Fillable {
    property: &'static str,
    ty: Type,
}

impl std::fmt::Debug for Fillable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fillable")
            .field("property", &self.property)
            .finish_non_exhaustive()
    }
}

/// The script globals of a compiled config, and what is wrong with the declarations.
#[derive(Debug, Default)]
pub(crate) struct Declared {
    /// The script globals that can run.
    pub(crate) scripts: Vec<Declaration>,
    /// Errors without a place, naming the global and the property; a global with a problem isn't
    /// in [`scripts`](Self::scripts).
    pub(crate) problems: Vec<Diagnostic>,
}

/// The script globals among `definition`'s globals, other than the library's (`library`) and the
/// config's own `State`, `Saved` and `Settings`.
pub(crate) fn declare(definition: &ComponentDefinition, library: &[&str]) -> Declared {
    let mut declared = Declared::default();
    for global in definition.globals() {
        if library.contains(&global.as_str()) || CONFIG_GLOBALS.contains(&global.as_str()) {
            continue;
        }
        let Some(properties) = definition.global_properties_and_callbacks(&global) else {
            continue;
        };
        let properties: Vec<_> = properties.collect();
        if !properties.iter().any(|(name, _)| reserved(name)) {
            continue;
        }
        let mut problems = Vec::new();
        let declaration = declaration(&global, &properties, &mut problems);
        if problems.is_empty() {
            declared.scripts.extend(declaration);
        }
        declared.problems.extend(problems);
    }
    declared
}

/// Whether a property's name starts with `script`, as `script` and `script-interval` do.
pub(crate) fn reserved(name: &str) -> bool {
    name.replace('_', "-").starts_with("script")
}

/// What is wrong with a property that is named or typed as a script global can't have, if
/// anything.
fn misdeclared(
    property: &str,
    ty: &Type,
    problem: &dyn Fn(&str) -> Diagnostic,
) -> Option<Diagnostic> {
    if reserved(property) {
        Some(
            problem("starts with the reserved `script`")
                .note("names starting with `script` belong to `script` and `script-interval`")
                .help("rename the property"),
        )
    } else if property.starts_with("wants-") {
        Some(
            problem("is a wish")
                .note("a script global has no wishes")
                .help("read a property, ask a pure callback, or ask `<property>-every(interval)`"),
        )
    } else if matches!(ty, Type::Image) {
        Some(
            problem("is an `image`")
                .note("a script prints a path")
                .help("declare a `string` and pass it to `Images.contain` or `Images.cover`"),
        )
    } else {
        None
    }
}

fn declaration(
    global: &str,
    properties: &[(String, (Type, PropertyVisibility))],
    problems: &mut Vec<Diagnostic>,
) -> Option<Declaration> {
    let found = problems.len();
    let mut declaration = Declaration {
        global: leak(global),
        fillable: Vec::new(),
        available: None,
        availability: None,
        callbacks: Vec::new(),
        queries: Vec::new(),
        rates: Vec::new(),
    };
    let mut has_script = false;
    let mut rates = Vec::new();
    for (property, (ty, visibility)) in properties {
        let property = property.replace('_', "-");
        let problem = |message: &str| Diagnostic::error(format!("`{global}.{property}` {message}"));
        match ty {
            Type::Callback(function) => {
                if property.ends_with("-every") {
                    rates.push((property.clone(), Arc::clone(function)));
                } else if function.return_type == Type::Void {
                    declaration.callbacks.push(property.clone());
                } else if matches!(function.return_type, Type::Image) {
                    problems.push(
                        problem("returns an `image`")
                            .note("a script answers with JSON")
                            .help("return a `string` path and pass it to `Images.contain` or `Images.cover`"),
                    );
                } else {
                    declaration.queries.push(AskDecl {
                        name: leak(&property),
                        returns: function.return_type.clone(),
                    });
                }
                continue;
            }
            Type::Function(_) => continue,
            _ => {}
        }
        if *visibility == PropertyVisibility::Private {
            continue;
        }
        if property == "script" {
            has_script = true;
            if *ty != Type::Array(Arc::new(Type::String)) {
                problems.push(
                    problem(&format!("is `{ty}`, not `[string]`"))
                        .help("declare it as `out property <[string]> script`"),
                );
            }
        } else if property == "script-interval" {
            if *ty != Type::Duration {
                problems.push(
                    problem(&format!("is `{ty}`, not `duration`"))
                        .help("declare it as a `duration`"),
                );
            }
        } else if let Some(found) = misdeclared(&property, ty, &problem) {
            problems.push(found);
        } else if matches!(
            visibility,
            PropertyVisibility::Input | PropertyVisibility::InOut
        ) {
            match (property.as_str(), ty) {
                ("available", Type::Bool) => declaration.available = Some(leak(&property)),
                ("availability", Type::Enumeration(declared))
                    if declared.name == "ServiceAvailability" =>
                {
                    declaration.availability = Some(leak(&property));
                }
                ("availability", _) => problems.push(
                    problem("is not a `ServiceAvailability`")
                        .help("declare it as the `ServiceAvailability` of `@atria/lib.slint`"),
                ),
                ("unavailable-reason", _) => problems.push(
                    problem("is not a script property")
                        .help("declare `in property <ServiceAvailability> availability`"),
                ),
                _ => declaration.fillable.push(Fillable {
                    property: leak(&property),
                    ty: ty.clone(),
                }),
            }
        }
    }
    if !has_script {
        problems.push(
            Diagnostic::error(format!(
                "`{global}` has `script…` properties but no `script`"
            ))
            .help("declare `out property <[string]> script`"),
        );
    }
    declare_rates(global, rates, &mut declaration, problems);
    (problems.len() == found).then_some(declaration)
}

/// Adds the rate asks `rates` of `declaration`, whose fillable properties are known now, and
/// tells what is wrong with the others.
fn declare_rates(
    global: &str,
    rates: Vec<(String, Arc<Function>)>,
    declaration: &mut Declaration,
    problems: &mut Vec<Diagnostic>,
) {
    for (name, function) in rates {
        let problem = |message: &str| Diagnostic::error(format!("`{global}.{name}` {message}"));
        let property = name.strip_suffix("-every").unwrap_or(&name);
        let Some(fillable) = declaration
            .fillable
            .iter()
            .find(|fillable| fillable.property == property)
        else {
            problems.push(
                problem(&format!(
                    "asks the rate of `{property}`, which the script doesn't fill"
                ))
                .help(format!("declare `{property}` as an `in` property")),
            );
            continue;
        };
        if function.args != [Type::Duration] || function.return_type != fillable.ty {
            problems.push(problem("has the wrong signature").help(format!(
                "declare `pure callback {name}(duration) -> {}`",
                fillable.ty
            )));
            continue;
        }
        declaration.rates.push(RateDecl {
            name: leak(&name),
            property: fillable.property,
        });
    }
}

/// `name` for the lifetime of the process: a global's name is `&'static` where uses and updates
/// are addressed, and a config's names are few and repeat across reloads.
fn leak(name: &str) -> &'static str {
    static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = names.get(name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(leaked);
    leaked
}

impl Declaration {
    /// The properties a window's read counts, indexed by [`PropertyId::index`]: the fillable ones,
    /// then `available` and `availability`.
    fn read_properties(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.fillable
            .iter()
            .map(|fillable| fillable.property)
            .chain(self.available)
            .chain(self.availability)
    }
}

/// What every binding shares: where programs start and tell, and the run numbers.
struct Context {
    commands: Commands,
    /// `None` for windows that only check a config, whose programs never start.
    spawner: Option<atria_core::runtime::Services>,
    /// The first service index past the registry's: a binding's uses and updates are addressed
    /// by it plus the binding's place.
    first: usize,
    /// The number of the latest program started, across every binding and reload: an update
    /// of a stopped program never passes for a newer one's.
    runs: Cell<u64>,
    /// While set, no binding acts on its demand: a reload's windows are being swapped.
    frozen: Cell<bool>,
}

/// The bindings of the loaded config's script globals. UI thread.
pub(crate) struct Scripts {
    context: Rc<Context>,
    bindings: RefCell<Vec<Rc<Binding>>>,
    /// Whether a load declared them; the second step of a first load declares them only when
    /// the first had no window.
    declared: Cell<bool>,
}

impl Scripts {
    /// No bindings yet. `first` is the registry's length.
    pub(crate) fn new(
        commands: Commands,
        spawner: Option<atria_core::runtime::Services>,
        first: usize,
    ) -> Self {
        Self {
            context: Rc::new(Context {
                commands,
                spawner,
                first,
                runs: Cell::new(0),
                frozen: Cell::new(false),
            }),
            bindings: RefCell::default(),
            declared: Cell::new(false),
        }
    }

    /// Serves the script globals `definition` declares in place of the earlier config's: a
    /// global declared as before keeps its binding, with its program and the values it printed,
    /// as a service the new windows reference keeps running; the others' programs stop. What is
    /// wrong with a declaration is logged. Every window declares the same globals, so one tells.
    pub(crate) fn replace(&self, definition: Option<&ComponentDefinition>, library: &[&str]) {
        let declared = definition
            .map(|definition| declare(definition, library))
            .unwrap_or_default();
        for problem in &declared.problems {
            error!(
                problem = %problem.short(Path::new("")),
                help = problem.help.as_deref(),
                "config error"
            );
        }
        let mut old = self.bindings.take();
        let bindings: Vec<Rc<Binding>> = declared
            .scripts
            .into_iter()
            .enumerate()
            .map(|(at, declaration)| {
                let kept = old
                    .iter()
                    .position(|binding| binding.declaration == declaration)
                    .map(|found| old.swap_remove(found));
                match kept {
                    Some(binding) => {
                        binding.service.set(self.context.first + at);
                        binding
                    }
                    None => Binding::new(declaration, at, &self.context),
                }
            })
            .collect();
        self.declared.set(definition.is_some());
        *self.bindings.borrow_mut() = bindings;
        // the bindings left stop their programs as they drop, outside the borrow
        drop(old);
    }

    /// [`replace`](Self::replace) unless a load declared them already.
    pub(crate) fn add(&self, definition: Option<&ComponentDefinition>, library: &[&str]) {
        if !self.declared.get() {
            self.replace(definition, library);
        }
    }

    /// Connects `instance`'s copies of the script globals its definition references: links them
    /// to the common properties, implements their callbacks, watches their `script` and
    /// `script-interval`, and adds their uses to `uses`.
    pub(crate) fn connect(&self, instance: &ComponentInstance, uses: &mut Vec<Rc<Use>>) {
        let bindings = self.bindings.borrow().clone();
        if bindings.is_empty() {
            return;
        }
        let definition = instance.definition();
        let referenced = definition.referenced_globals();
        for binding in bindings {
            let global = binding.declaration.global;
            if referenced.iter().any(|name| name == global)
                && definition.globals().any(|name| name == global)
            {
                uses.push(binding.connect(instance));
            }
        }
    }

    /// Handles what a program's run `run` told: the run of the binding that started it, which
    /// may have moved since, as a reload that kept it does.
    pub(crate) fn update(&self, run: u64, update: &live::Update) {
        let binding = self
            .bindings
            .borrow()
            .iter()
            .find(|binding| binding.runs(run))
            .cloned();
        if let Some(binding) = binding {
            binding.update(update);
        }
    }

    /// Sends binding `index` the demand of the windows there now. Returns whether its program
    /// started, which has output to deliver.
    pub(crate) fn recompute(&self, index: usize) -> bool {
        let binding = self.bindings.borrow().get(index).cloned();
        binding.is_some_and(|binding| binding.recompute())
    }

    /// What binding `index`'s program says when it has printed its first line since it started,
    /// with the global's name; `None` when it doesn't run or has printed already.
    pub(crate) fn delivered(&self, index: usize) -> Option<(&'static str, live::Wait)> {
        let binding = self.bindings.borrow().get(index).cloned()?;
        binding
            .delivered()
            .map(|wait| (binding.declaration.global, wait))
    }

    /// Holds every binding's demand while a reload swaps its windows.
    pub(crate) fn freeze(&self) {
        self.context.frozen.set(true);
    }

    /// Ends the hold, and has every binding act on the demand of the windows there now.
    pub(crate) fn thaw(&self) {
        self.context.frozen.set(false);
        let bindings = self.bindings.borrow().clone();
        for binding in bindings {
            binding.recompute();
        }
    }

    /// Each script global as `msg status` shows it: the config's own, so always wanted.
    pub(crate) fn status(&self) -> Vec<ipc::Service> {
        let now = Instant::now();
        self.bindings
            .borrow()
            .iter()
            .map(|binding| binding.status(now))
            .collect()
    }

    /// The name of `property` of a script global, for `msg stats`.
    pub(crate) fn property_name(&self, property: PropertyId) -> Option<&'static str> {
        self.bindings
            .borrow()
            .iter()
            .find(|binding| binding.declaration.global == property.global)
            .and_then(|binding| binding.declaration.read_properties().nth(property.index))
    }

    /// The service index of script global `global`, for a test that pumps its updates.
    #[cfg(test)]
    pub(crate) fn index_of(&self, global: &str) -> Option<usize> {
        self.bindings
            .borrow()
            .iter()
            .position(|binding| binding.declaration.global == global)
            .map(|at| self.context.first + at)
    }
}

/// Whether a followed program has gone, given the availability it shows now; `up` remembers that
/// it was available.
fn left(up: &mut bool, now: &Availability) -> bool {
    *up |= *now == Availability::Available;
    (*up && *now != Availability::Available) || matches!(now, Availability::Unavailable { .. })
}

/// One script global's program as the windows meet it.
struct Binding {
    declaration: Declaration,
    context: Rc<Context>,
    /// Its service index: [`Context::first`] plus its place, which a reload may change.
    service: Cell<usize>,
    /// The common properties of what the program fills.
    linked: Linked,
    /// The windows connected to it.
    windows: RefCell<Vec<Connected>>,
    state: RefCell<State>,
    /// Counts the answers shown: a binding that calls an ask reads it, so it runs again when
    /// one changes.
    answered: Pin<Rc<Property<u32>>>,
    counts: RefCell<Counts>,
    this: Weak<Binding>,
}

/// A window connected to a binding.
struct Connected {
    instance: slint::Weak<ComponentInstance>,
    usage: Weak<Use>,
    /// Restarts the program when the window's `script` or `script-interval` changes.
    _spec: ChangeTracker,
}

/// A started program.
struct Running {
    run: u64,
    spec: Spec,
    mailbox: Mailbox<Program>,
    snapshot: watch::Receiver<SnapshotOf<Program>>,
    availability: watch::Receiver<Availability>,
    handle: ServiceHandle,
}

#[derive(Default)]
struct State {
    /// The declared program and interval, once a window said.
    spec: Option<Spec>,
    running: Option<Running>,
    /// The demand the program heard last.
    sent: Option<Demand<ScriptReads, ScriptQuery>>,
    /// What the running program said, as it printed it.
    values: Map<String, Json>,
    /// What `values` fill, by property, converted once.
    converted: BTreeMap<&'static str, Value>,
    /// The program's answers as it gave them, and converted to the asks' types.
    raw_answers: HashMap<ScriptQuery, Json>,
    answers: HashMap<ScriptQuery, Value>,
    /// What the program says of `availability`.
    says: Said,
    /// The program's availability; `None` while none runs.
    availability: Option<Availability>,
    /// Whether the running program has printed a line since it started.
    printed: bool,
    /// What waits for its first line.
    waiting: Vec<oneshot::Sender<()>>,
    /// The keys a warning went out for since the program started.
    warned: BTreeSet<String>,
    /// Whether the counting windows read or ask the global, as of the last recompute.
    demanded: bool,
    /// The calls that keep the program running until their effect lands, each by its hold.
    kept: usize,
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(running) = self.state.get_mut().running.take() {
            running.handle.stop();
        }
    }
}

impl Binding {
    fn new(declaration: Declaration, at: usize, context: &Rc<Context>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            declaration,
            context: Rc::clone(context),
            service: Cell::new(context.first + at),
            linked: Linked::default(),
            windows: RefCell::default(),
            state: RefCell::default(),
            answered: Rc::pin(Property::new(0)),
            counts: RefCell::default(),
            this: Weak::clone(this),
        })
    }

    fn connect(&self, instance: &ComponentInstance) -> Rc<Use> {
        let global = self.declaration.global;
        // linked, a property the config binds would keep the one value it had
        let filled = |name: &str| {
            self.declaration
                .read_properties()
                .any(|property| same_name(property, name))
                && !instance
                    .global_property_handle(global, name)
                    .is_some_and(|handle| handle.as_ref().has_binding())
        };
        if self.linked.attach_where(global, instance, filled) {
            self.show_all();
        }
        let spec = read_spec(instance, global);
        // what the global's own `script` is built on has a dependent now, the binding of
        // `script`, which the runtime reads: no window's read
        let built = Box::pin(PropertyTracker::default());
        built.as_ref().evaluate(|| read_spec(instance, global));
        let reads = self
            .declaration
            .read_properties()
            .enumerate()
            .filter_map(|(index, property)| {
                let handle = instance.global_property_handle(global, property)?;
                // a window's binding that ran at its creation (a `changed` handler, an `init`)
                // has a dependent too, so the script's own is told apart by marking the property
                (!(handle.as_ref().has_dependents()
                    && is_built_on(&built, &handle, || read_spec(instance, global))))
                .then(|| Read {
                    handle,
                    property: PropertyId::new(global, index),
                    presence: false,
                })
            })
            .collect();
        let usage = Rc::new(Use::new(self.service.get(), global, reads));
        self.connect_callbacks(instance, &usage);
        self.connect_asks(instance, &usage);
        self.connect_rates(instance, &usage);
        let connected = Connected {
            instance: instance.as_weak(),
            usage: Rc::downgrade(&usage),
            _spec: self.watch_spec(instance),
        };
        {
            let mut windows = self.windows.borrow_mut();
            windows.retain(|window| window.instance.upgrade().is_some());
            windows.push(connected);
        }
        self.set_spec(spec);
        usage
    }

    /// Writes every converted value and the availability into the common properties: for the
    /// first window, which made them.
    fn show_all(&self) {
        let converted = self.state.borrow().converted.clone();
        for (property, value) in converted {
            self.set(property, value);
        }
        self.show_availability();
    }

    fn set(&self, property: &str, value: Value) {
        if let Some(common) = self.linked.common(self.declaration.global, property) {
            common.as_ref().set(value);
        }
    }

    /// Why the global is unavailable, `None` while it is: the program's own say while it runs
    /// and is up, the runtime's otherwise.
    fn shown_availability(&self) -> Option<UnavailableReason> {
        let state = self.state.borrow();
        match &state.availability {
            Some(Availability::Available) => match state.says {
                Said::Unavailable(reason) => Some(reason),
                Said::Nothing | Said::Available => None,
            },
            Some(other) => other.reason(),
            None => Some(UnavailableReason::NotRunning),
        }
    }

    fn show_availability(&self) {
        let reason = self.shown_availability();
        if let Some(property) = self.declaration.available {
            self.set(property, Value::Bool(reason.is_none()));
        }
        if let Some(property) = self.declaration.availability {
            let variant = reason.map_or("available", UnavailableReason::variant);
            self.set(
                property,
                Value::EnumerationValue("ServiceAvailability".into(), variant.into()),
            );
        }
    }

    fn connect_callbacks(&self, instance: &ComponentInstance, usage: &Rc<Use>) {
        let global = self.declaration.global;
        for callback in &self.declaration.callbacks {
            let this = Weak::clone(&self.this);
            let usage = Rc::downgrade(usage);
            let name = callback.clone();
            let handler = move |args: &[Value]| {
                if let Some(binding) = this.upgrade() {
                    // what the window does now reaches the program before the call
                    if let Some(usage) = usage.upgrade() {
                        usage.settle();
                    }
                    binding.recompute();
                    binding.call(&name, args);
                }
                Value::Void
            };
            if let Err(error) = instance.set_global_callback(global, callback, handler) {
                error!(
                    global,
                    callback,
                    error = &error as &dyn std::error::Error,
                    "handling a script global's callback"
                );
            }
        }
    }

    /// Answers the global's pure callbacks in `instance` from what the program said: the calling
    /// binding's call is live while it lives, and the binding runs again when an answer changes.
    fn connect_asks(&self, instance: &ComponentInstance, usage: &Rc<Use>) {
        let global = self.declaration.global;
        for query in &self.declaration.queries {
            let (name, returns) = (query.name, query.returns.clone());
            let this = Weak::clone(&self.this);
            let usage = Rc::downgrade(usage);
            let answered = Pin::clone(&self.answered);
            let result = instance.set_global_callback(global, name, move |args| {
                let (Some(binding), Some(usage), Some(mut values)) =
                    (this.upgrade(), usage.upgrade(), convert::arguments(args))
                else {
                    return pending(&returns);
                };
                usage.touch(name, &values);
                answered.as_ref().get();
                let answer = ask_of(name, &values)
                    .and_then(|ask| binding.state.borrow().answers.get(&ask).cloned());
                convert::wipe(&mut values);
                answer.unwrap_or_else(|| pending(&returns))
            });
            if let Err(error) = result {
                error!(
                    global,
                    ask = name,
                    error = &error as &dyn std::error::Error,
                    "answering a script global's ask"
                );
            }
        }
    }

    /// Answers the global's rate asks in `instance` with the property's value, which the
    /// program's lines fill: the call is live while its binding lives.
    fn connect_rates(&self, instance: &ComponentInstance, usage: &Rc<Use>) {
        let global = self.declaration.global;
        for rate in &self.declaration.rates {
            let common = self.linked.common(global, rate.property);
            let result = instance.set_global_callback(
                global,
                rate.name,
                rate_handler(rate.name, common, usage),
            );
            if let Err(error) = result {
                error!(
                    global,
                    ask = rate.name,
                    error = &error as &dyn std::error::Error,
                    "answering a script global's rate ask"
                );
            }
        }
    }

    /// Restarts the program as `instance`'s `script` and `script-interval` change.
    fn watch_spec(&self, instance: &ComponentInstance) -> ChangeTracker {
        let tracker = ChangeTracker::default();
        tracker.init(
            (
                instance.as_weak(),
                self.declaration.global,
                Weak::clone(&self.this),
            ),
            |(instance, global, _)| {
                instance
                    .upgrade()
                    .map(|instance| read_spec(&instance, global))
            },
            |(_, _, this), spec| {
                if let (Some(binding), Some(spec)) = (this.upgrade(), spec) {
                    binding.set_spec(spec.clone());
                }
            },
        );
        tracker
    }

    fn set_spec(&self, spec: Spec) {
        {
            let mut state = self.state.borrow_mut();
            if state.spec.as_ref() == Some(&spec) {
                return;
            }
            state.spec = Some(spec);
        }
        self.recompute();
    }

    /// Joins what the counting windows do with the global, and starts, restarts or stops the
    /// program, or tells it, as that says. Nothing while frozen: the thaw does it. Returns whether
    /// the program started.
    fn recompute(&self) -> bool {
        if self.context.frozen.get() {
            return false;
        }
        let mut reads = ScriptReads::default();
        let mut queries: Vec<ScriptQuery> = Vec::new();
        self.windows
            .borrow_mut()
            .retain(|window| window.usage.strong_count() > 0);
        for window in self.windows.borrow().iter() {
            let Some(usage) = window.usage.upgrade() else {
                continue;
            };
            let (read, calls) = usage.counted();
            for property in read {
                if let Some(name) = self.declaration.read_properties().nth(property.index) {
                    reads.read(name, None);
                }
            }
            for (callback, arguments) in calls {
                if let Some(rate) = self
                    .declaration
                    .rates
                    .iter()
                    .find(|rate| rate.name == callback)
                {
                    if let Some(interval) = interval_of(&arguments) {
                        reads.read(rate.property, Some(interval));
                    }
                } else if let Some(ask) = ask_of(callback, &arguments)
                    && !queries.contains(&ask)
                {
                    queries.push(ask);
                }
            }
        }
        let demanded = !reads.0.is_empty() || !queries.is_empty();
        let active = {
            let mut state = self.state.borrow_mut();
            state.demanded = demanded;
            demanded || state.kept > 0
        };
        let demand = Demand {
            wants: reads,
            queries,
        };
        self.reconcile(active, demand)
    }

    /// Whether the program started.
    fn reconcile(&self, active: bool, demand: Demand<ScriptReads, ScriptQuery>) -> bool {
        let (wanted, current) = {
            let state = self.state.borrow();
            let wanted = state
                .spec
                .clone()
                .filter(|spec| active && !spec.command.is_empty());
            let current = state.running.as_ref().map(|running| running.spec.clone());
            (wanted, current)
        };
        match (current, &wanted) {
            (Some(current), Some(spec)) if current == *spec => {
                self.tell(demand);
                return false;
            }
            (None, None) => return false,
            _ => {}
        }
        if let Some(old) = self.state.borrow_mut().running.take() {
            tracing::info!(target: "atria_test", event = "script_stopped", global = self.declaration.global);
            info!(
                global = self.declaration.global,
                "script stopped: nothing reads or asks it"
            );
            old.handle.stop();
        }
        let started = wanted.is_some();
        if let Some(spec) = wanted {
            self.start(spec);
            self.tell(demand);
        } else {
            let mut state = self.state.borrow_mut();
            state.availability = None;
            state.sent = None;
        }
        self.show_availability();
        started && self.state.borrow().running.is_some()
    }

    /// A wait for the running program's first line, unless it printed one already or none runs.
    fn delivered(&self) -> Option<live::Wait> {
        let mut state = self.state.borrow_mut();
        if state.printed || state.running.is_none() {
            return None;
        }
        let (told, line) = oneshot::channel();
        state.waiting.push(told);
        Some(Box::pin(async move {
            // a program that stops ends the sender, and nobody waits for it then
            line.await.unwrap_or_default();
        }))
    }

    fn tell(&self, demand: Demand<ScriptReads, ScriptQuery>) {
        let mut state = self.state.borrow_mut();
        if state.sent.as_ref() == Some(&demand) {
            return;
        }
        if let Some(running) = &state.running {
            debug!(global = self.declaration.global, ?demand, "demand");
            running.mailbox.demand(demand.clone());
            state.sent = Some(demand);
        }
    }

    fn start(&self, spec: Spec) {
        let Some(services) = &self.context.spawner else {
            return;
        };
        let run = self.context.runs.get().wrapping_add(1);
        self.context.runs.set(run);
        let spawned = match services.spawn::<Program>(spec.clone()) {
            Ok(spawned) => spawned,
            Err(error) => {
                error!(
                    global = self.declaration.global,
                    error = &error as &dyn std::error::Error,
                    "not starting the script"
                );
                return;
            }
        };
        let commands = self.context.commands.clone();
        let service = self.service.get();
        let tell: Tell = Arc::new(move |update| {
            commands.send(Command::Service {
                service,
                run,
                update,
            });
        });
        services.runtime().spawn(live::forward(
            spawned.snapshot.clone(),
            spawned.availability.clone(),
            spawned.events,
            spawned.handle.clone(),
            tell,
        ));
        tracing::info!(target: "atria_test", event = "script_started", global = self.declaration.global);
        info!(global = self.declaration.global, "script started");
        let mut state = self.state.borrow_mut();
        state.values.clear();
        state.raw_answers.clear();
        state.says = Said::Nothing;
        state.warned.clear();
        state.availability = Some(Availability::Starting);
        state.printed = false;
        state.waiting.clear();
        state.sent = None;
        state.running = Some(Running {
            run,
            spec,
            mailbox: spawned.mailbox,
            snapshot: spawned.snapshot,
            availability: spawned.availability,
            handle: spawned.handle,
        });
    }

    /// Sends a call of the global to the program, which a call starts when no read or ask runs it.
    /// A program that runs for calls stops once the last one's effect has landed: an interval
    /// program's run has ended, or a followed program has left by itself or [`ACTION_BOUND`] has
    /// passed since the last call. Arguments never reach the log.
    fn call(&self, callback: &str, args: &[Value]) {
        let global = self.declaration.global;
        let args: Result<Vec<_>, _> = args
            .iter()
            .map(slint_interpreter::json::value_to_json)
            .collect();
        let Ok(args) = args else {
            debug!(global, callback, "call dropped: an argument can't be sent");
            return;
        };
        if self.state.borrow().running.is_none() {
            let spec = self.state.borrow().spec.clone();
            if let Some(spec) = spec.filter(|spec| !spec.command.is_empty()) {
                debug!(global, callback, "a call starts the script");
                self.start(spec);
                self.show_availability();
            }
        }
        let (quiet, mut availability, follows) = {
            let state = self.state.borrow();
            let Some(running) = &state.running else {
                debug!(global, callback, "call dropped: the script isn't running");
                return;
            };
            running.mailbox.act(Call {
                name: callback.to_owned(),
                args,
            });
            if state.demanded && state.kept == 0 {
                return;
            }
            (
                running.mailbox.quiet(),
                running.availability.clone(),
                running.spec.interval.is_zero(),
            )
        };
        self.state.borrow_mut().kept += 1;
        let this = Weak::clone(&self.this);
        let task = async move {
            let landed = async {
                if follows {
                    // its process is out for as long as it runs, so the actor is never quiet and
                    // nothing says when it has answered: it stays for the bound, or leaves by itself
                    let mut up = false;
                    while availability.changed().await.is_ok() {
                        if left(&mut up, &availability.borrow_and_update()) {
                            return;
                        }
                    }
                } else {
                    quiet.await;
                }
            };
            let mut deadline = pin!(After::new(ACTION_BOUND));
            tokio::select! {
                () = landed => {}
                () = &mut deadline => {
                    if !follows {
                        warn!(global, "a script's run didn't end in time: the program stops");
                    }
                }
            }
            if let Some(binding) = this.upgrade() {
                binding.apply();
                ChangeTracker::run_change_handlers();
                binding.release_call();
            }
        };
        // without an event loop the program stops with the call
        if slint::spawn_local(task).is_err() {
            self.release_call();
        }
    }

    /// Ends one call's hold; the program stops when nothing else runs it.
    fn release_call(&self) {
        {
            let mut state = self.state.borrow_mut();
            state.kept = state.kept.saturating_sub(1);
        }
        self.recompute();
    }

    /// Whether its running program is run `run`.
    fn runs(&self, run: u64) -> bool {
        self.state
            .borrow()
            .running
            .as_ref()
            .is_some_and(|running| running.run == run)
    }

    fn update(&self, update: &live::Update) {
        if matches!(update, live::Update::Changed) {
            self.apply();
        }
    }

    /// Shows what the running program published last, and its availability.
    fn apply(&self) {
        let started = Instant::now();
        let (snapshot, availability) = {
            let state = self.state.borrow();
            let Some(running) = &state.running else {
                return;
            };
            // cloned out at once: the actor's next publish waits for the borrow
            let snapshot = running.snapshot.borrow().clone();
            let availability = running.availability.borrow().clone();
            (snapshot, availability)
        };
        if snapshot.value.printed {
            let told = {
                let mut state = self.state.borrow_mut();
                state.printed = true;
                std::mem::take(&mut state.waiting)
            };
            for told in told {
                // a call that stopped waiting is gone
                told.send(()).unwrap_or_default();
            }
        }
        let sets = self.take_values(&snapshot.value.values);
        for (property, value) in sets {
            self.set(property, value);
        }
        if self.take_answers(&snapshot.value.answers) {
            let answered = self.answered.as_ref();
            answered.set(answered.get_untracked().wrapping_add(1));
        }
        let changed = {
            let mut state = self.state.borrow_mut();
            let changed = state.availability.as_ref() != Some(&availability);
            state.availability = Some(availability.clone());
            changed
        };
        self.show_availability();
        self.counts
            .borrow_mut()
            .applied(started, changed.then_some(&availability));
    }

    /// Records what the program said; the keys that changed are converted to their properties'
    /// types and returned to be set.
    fn take_values(&self, values: &Map<String, Json>) -> Vec<(&'static str, Value)> {
        let global = self.declaration.global;
        let mut sets = Vec::new();
        let mut state = self.state.borrow_mut();
        for (key, value) in values {
            if state.values.get(key) == Some(value) {
                continue;
            }
            // `available` alone follows the program's say too
            let declared =
                self.declaration.available.is_some() || self.declaration.availability.is_some();
            if declared && same_name("availability", key) {
                let said = value.as_str().and_then(|said| {
                    if said == "available" {
                        return Some(Said::Available);
                    }
                    UnavailableReason::ALL
                        .into_iter()
                        .find(|reason| reason.variant() == said)
                        .map(Said::Unavailable)
                });
                match (said, value) {
                    (Some(said), _) => state.says = said,
                    (None, Json::Null) => {}
                    (None, _) => warn_once(
                        &mut state,
                        global,
                        key,
                        "not a value of `ServiceAvailability`",
                    ),
                }
                continue;
            }
            let Some(fillable) = self
                .declaration
                .fillable
                .iter()
                .find(|fillable| same_name(fillable.property, key))
            else {
                if !matches!(value, Json::Null) {
                    warn_once(&mut state, global, key, "no such property to fill");
                }
                continue;
            };
            let Some(converted) = convert_json(value, &fillable.ty, key, |problem| {
                warn_once(&mut state, global, key, problem);
            }) else {
                continue;
            };
            state.converted.insert(fillable.property, converted.clone());
            sets.push((fillable.property, converted));
        }
        state.values.clone_from(values);
        sets
    }

    /// Records the program's answers, converted to the asks' types; whether they changed.
    fn take_answers(&self, answers: &HashMap<ScriptQuery, Json>) -> bool {
        let global = self.declaration.global;
        let mut state = self.state.borrow_mut();
        if state.raw_answers == *answers {
            return false;
        }
        let mut converted = HashMap::with_capacity(answers.len());
        for (ask, answer) in answers {
            let Some(query) = self
                .declaration
                .queries
                .iter()
                .find(|query| query.name == ask.name)
            else {
                continue;
            };
            if let Some(value) = convert_json(answer, &query.returns, ask.name, |problem| {
                warn_once(&mut state, global, ask.name, problem);
            }) {
                converted.insert(ask.clone(), value);
            }
        }
        state.answers = converted;
        state.raw_answers.clone_from(answers);
        true
    }

    fn status(&self, now: Instant) -> ipc::Service {
        let ago = |at: Option<Instant>| {
            at.map(|at| {
                u64::try_from(now.saturating_duration_since(at).as_millis()).unwrap_or(u64::MAX)
            })
        };
        let reason = self.shown_availability();
        let reason = reason.map_or("", UnavailableReason::as_str);
        let running = self.state.borrow().running.is_some();
        let counts = self.counts.borrow();
        ipc::Service {
            global: self.declaration.global.to_owned(),
            available: Some(reason.is_empty()),
            waiting_for: if running { waiting_for(reason) } else { "" }.to_owned(),
            unavailable_reason: reason.to_owned(),
            snapshots: counts.updates,
            last_snapshot_ms_ago: ago(counts.last),
            apply_us: counts.apply_ns / 1000,
            apply_max_us: counts.apply_max_ns / 1000,
            running,
            wanted: true,
            since_ms_ago: ago(counts.since),
            restarts: counts.restarts,
            last_error: counts.last_error.clone(),
            ..ipc::Service::default()
        }
    }
}

/// What a program says of its availability.
#[derive(Debug, Clone, Copy, Default)]
enum Said {
    #[default]
    Nothing,
    Available,
    Unavailable(UnavailableReason),
}

/// The interval in milliseconds a rate ask's `arguments` ask for: at least the shortest a rate
/// reads at; `None` for none, which asks nothing.
fn interval_of(arguments: &[atria_core::definition::Value]) -> Option<u64> {
    let [atria_core::definition::Value::Number(milliseconds)] = arguments else {
        return None;
    };
    let interval = Duration::try_from_secs_f64(milliseconds / 1000.0).ok()?;
    (!interval.is_zero())
        .then(|| u64::try_from(interval.max(RateAskDef::FLOOR).as_millis()).ok())
        .flatten()
}

/// The ask that a binding's call of `name` with `arguments` stands for; `None` when an
/// argument can't be sent, so it is never asked.
fn ask_of(name: &'static str, arguments: &[atria_core::definition::Value]) -> Option<ScriptQuery> {
    let args: Result<Vec<Json>, _> = arguments
        .iter()
        .map(|argument| slint_interpreter::json::value_to_json(&convert::to_slint(argument, None)))
        .collect();
    Some(ScriptQuery {
        name,
        args: Json::Array(args.ok()?).to_string(),
    })
}

/// What an ask answers until the program has: the default of its type, with a `pending` bool
/// field of a struct set.
fn pending(returns: &Type) -> Value {
    let mut value = default_value_for_type(returns);
    if let Value::Struct(fields) = &mut value
        && matches!(fields.get_field("pending"), Some(Value::Bool(false)))
    {
        fields.set_field("pending".into(), Value::Bool(true));
    }
    value
}

/// `value` converted to `ty` as the settings conversion converts; `None`, with the problem told,
/// when it doesn't fit, and for `null`, which fills nothing.
fn convert_json(
    value: &Json,
    ty: &Type,
    key: &str,
    mut problem: impl FnMut(&str),
) -> Option<Value> {
    let Some(setting) = toml_of(value) else {
        if !matches!(value, Json::Null) {
            problem("a value that doesn't fit the property");
        }
        return None;
    };
    let mut messages = Vec::new();
    let converted = from_toml(
        &setting,
        ty,
        &default_value_for_type(ty),
        key,
        &mut messages,
    );
    if !messages.is_empty() {
        problem(&messages.join("; "));
    }
    converted
}

/// Warns about `key` once per run of the program, naming the global and the key, never the value.
fn warn_once(state: &mut State, global: &str, key: &str, problem: &str) {
    if state.warned.insert(key.to_owned()) {
        warn!(global, key, problem, "a script line was skipped");
    }
}

/// Whether `built`, which tracked a read of the program's `script` and `script-interval` with
/// `read`, depends on `property`: marking the property dirty reaches it, and it is evaluated again
/// to be clean for the next property.
fn is_built_on(
    built: &Pin<Box<PropertyTracker>>,
    property: &Pin<Rc<Property<Value>>>,
    read: impl FnOnce() -> Spec,
) -> bool {
    property.as_ref().mark_dirty();
    let dirty = built.is_dirty();
    if dirty {
        built.as_ref().evaluate(read);
    }
    dirty
}

fn read_spec(instance: &ComponentInstance, global: &'static str) -> Spec {
    let command = match instance.get_global_property(global, "script") {
        Ok(Value::Model(rows)) => rows
            .iter()
            .filter_map(|row| match row {
                Value::String(argument) => Some(argument.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let interval = match instance.get_global_property(global, "script-interval") {
        Ok(Value::Number(milliseconds)) => {
            Duration::try_from_secs_f64(milliseconds / 1000.0).unwrap_or_default()
        }
        _ => Duration::ZERO,
    };
    Spec {
        global,
        command,
        interval,
    }
}

/// A JSON value as the settings conversion reads values; `None` for `null`, which fills nothing,
/// and for anything holding one inside a list.
fn toml_of(value: &Json) -> Option<toml::Value> {
    Some(match value {
        Json::Null => return None,
        Json::Bool(flag) => toml::Value::Boolean(*flag),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => toml::Value::Integer(integer),
            None => toml::Value::Float(number.as_f64()?),
        },
        Json::String(text) => toml::Value::String(text.clone()),
        Json::Array(items) => {
            toml::Value::Array(items.iter().map(toml_of).collect::<Option<Vec<_>>>()?)
        }
        Json::Object(fields) => toml::Value::Table(
            fields
                .iter()
                .filter_map(|(key, field)| Some((key.clone(), toml_of(field)?)))
                .collect(),
        ),
    })
}

#[cfg(test)]
mod tests;
