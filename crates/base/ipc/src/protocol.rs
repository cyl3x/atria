//! The wire format: one JSON object per line, a [`Request`] from the client and a [`Response`]
//! from the shell.

use serde::{Deserialize, Serialize};

use crate::stats::{Service, Stats, Why};

/// The longest request line the server reads, newline excluded.
pub const MAX_LINE: u64 = 64 * 1024;

/// The protocol's version, which [`Request::Version`] answers. It goes up only for a change an
/// older client can't ignore; docs/guide/reference/ipc.md, "Stability", says what that covers.
pub const PROTOCOL: u32 = 1;

/// A command for the running shell, as it goes over the socket. `atria msg` builds one from
/// its command line; what only shapes its output (`--json`, `--watch`) stays in the CLI.
///
/// On the wire, the variant is the `command` field in kebab case, with the variant's fields next
/// to it: `{"command":"show","namespace":"switcher"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum Request {
    /// Reload the config and settings.toml.
    Reload,
    /// Quit the shell.
    Quit,
    /// Print the shell's version and the protocol's ([`PROTOCOL`]).
    Version,
    /// Show a window that starts hidden.
    Show {
        /// The window's layer-shell namespace.
        namespace: String,
        /// What the window reads as `Surface.argument`; empty for none. Left out on the wire
        /// when empty, as an older client sends it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        argument: String,
        /// Only the instance on this output, for a `per-output` window; every instance when left
        /// out. Left out on the wire when `None`, as an older client sends it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Hide a window that starts hidden.
    Hide {
        /// The window's layer-shell namespace.
        namespace: String,
        /// Only the instance on this output, for a `per-output` window; every instance when left
        /// out. Left out on the wire when `None`, as an older client sends it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Show a window that starts hidden if it's hidden, hide it otherwise. Without `output`, a
    /// `per-output` window is hidden when any instance is shown, and shown otherwise.
    Toggle {
        /// The window's layer-shell namespace.
        namespace: String,
        /// Only the instance on this output, for a `per-output` window; every instance when left
        /// out. Left out on the wire when `None`, as an older client sends it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// List the handlers and the windows that start hidden.
    List,
    /// Print the shell's own numbers: memory, the config's cost, windows, services, caches.
    ///
    /// Costs little while nobody asks: frames and updates are plain integer counters. `/proc` and
    /// the allocator are read when asked, and once around each config load and each window
    /// creation.
    Stats,
    /// Print what each service is doing: its state and since when, restarts, the last error,
    /// what it waits for, and whether it runs and the loaded config imports it. Answered at once
    /// from what the shell already holds.
    Status,
    /// Print why the service behind a global runs or doesn't: which loaded window definitions
    /// reference the global, what each counting window reads, asks and places of it, and which
    /// work items of the service run. Answered at once from what the shell already holds.
    Why {
        /// The global, as a config names it: `Network`.
        global: String,
    },
    /// The last warnings and errors the shell logged, oldest first, one per line in `value`. A
    /// diagnostic, like [`Request::Stats`]: its wording is not promised.
    Log,
    /// Call a handler: a public callback of the config's windows (see `list`).
    ///
    /// Arguments are text, converted to the handler's parameter types.
    Call {
        /// The handler's name (see [`Request::List`]).
        name: String,
        /// Its arguments, passed as strings.
        #[serde(default)]
        args: Vec<String>,
        /// Whether the client accepts [`Response::Pending`] and waits for the answer after it.
        /// Left out on the wire when false, as an older client sends it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wait: bool,
    },
    /// Send an internal action of the service behind a global, one no window's callback sends.
    ///
    /// Arguments are text, converted to the action's parameter types.
    Action {
        /// The global, as a config names it: `Network`.
        global: String,
        /// The action's name, such as `reconnect`.
        action: String,
        /// Its arguments, passed as strings.
        #[serde(default)]
        args: Vec<String>,
    },
    /// List the accessible elements of a window's Slint tree. Answered only by a shell started
    /// with `ATRIA_TEST_MODE=1`.
    Elements {
        /// The window's layer-shell namespace; every instance of a per-output window answers.
        namespace: String,
        /// Which elements; all of them with an accessible role when empty.
        #[serde(flatten)]
        selector: Selector,
        /// Only the instance on this output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Dump the element tree of the windows: each element's type, layout, geometry and opacity.
    /// Read-only, so a shell answers it outside test mode too. Alignment, padding and spacing
    /// are compiled into the children's geometry; a layout's kind is all the tree says of it.
    Tree {
        /// Only the windows with this layer-shell namespace; every window when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        /// Only the instance on this output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Run the accessible default action of the one element the selector names, without any input
    /// through Wayland. Answered only by a shell started with `ATRIA_TEST_MODE=1`; an error
    /// if the selector is empty or unless exactly one element matches.
    Activate {
        /// The window's layer-shell namespace.
        namespace: String,
        /// Which element; at least one field must be set.
        #[serde(flatten)]
        selector: Selector,
        /// Only the instance on this output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// Put a finger down and lift it at a point of a window, as a touch screen would, for tests:
    /// headless compositors have no touch device. Answered only by a shell started with
    /// `ATRIA_TEST_MODE=1`; an error unless exactly one window has the namespace.
    Tap {
        /// The window's layer-shell namespace.
        namespace: String,
        /// Where, in the window's logical pixels.
        x: i32,
        /// Where, in the window's logical pixels.
        y: i32,
    },
    /// The events the shell recorded after number `after`, for tests: facts inside the shell that
    /// a test waits on. Answered only by a shell started with `ATRIA_TEST_MODE=1`, with a
    /// [`TestEvents`] as JSON in `value`. Not public interface (decision 0036).
    TestEvents {
        /// The last number the client has seen; 0 for all.
        after: u64,
    },
}

/// What a [`Request::TestEvents`] answers, as JSON in the response's `value`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TestEvents {
    /// The number of the latest event the shell recorded; 0 when none.
    pub last: u64,
    /// How many events after the asked number the shell dropped: its ring overran.
    pub lost: u64,
    /// How many events of each name the shell recorded in all, the ones the ring dropped too.
    #[serde(default)]
    pub counts: std::collections::BTreeMap<String, u64>,
    /// The events after the asked number, oldest first.
    pub events: Vec<TestEvent>,
}

/// One event of the shell, as a `tracing` event with the target `atria_test`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TestEvent {
    /// Its number: 1 for the first, counting up by one.
    pub seq: u64,
    /// What happened, in snake case.
    pub event: String,
    /// The other fields of the event: text, numbers and booleans.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// The shell's answer to one [`Request`].
///
/// On the wire, the variant is the `status` field: `{"status":"ok"}`,
/// `{"status":"ok","value":"3"}`, `{"status":"ok","listing":{…}}`, `{"status":"ok","stats":{…}}`,
/// or `{"status":"error","code":"not-found","message":"…"}`; an error may carry `hints`, short
/// lines on what to do. A call with `wait` whose handler answers later first gets
/// `{"status":"pending"}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Response {
    /// Done.
    Ok {
        /// What a handler returned, when it returns a string. Left out on the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        /// What a [`Request::List`] asks for. Left out on the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listing: Option<Listing>,
        /// What a [`Request::Stats`] asks for. Left out on the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stats: Option<Box<Stats>>,
        /// What a [`Request::Elements`] asks for. Left out on the wire when empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        elements: Vec<Element>,
        /// What a [`Request::Status`] asks for, one entry per service. Left out on the wire when
        /// empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        services: Vec<Service>,
        /// What a [`Request::Version`] asks for next to the version in `value`: the protocol's
        /// number. Left out on the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<u32>,
        /// What a [`Request::Why`] asks for. Left out on the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<Box<Why>>,
        /// What a [`Request::Tree`] asks for. Left out on the wire when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree: Option<Box<Tree>>,
    },
    /// Not done.
    Error {
        /// What kind of failure, for a client to act on. Left out on the wire when
        /// [`ErrorCode::Unknown`].
        #[serde(default, skip_serializing_if = "ErrorCode::is_unknown")]
        code: ErrorCode,
        /// Why, for a person to read.
        message: String,
        /// What to try, one short line each. Left out on the wire when empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hints: Vec<String>,
    },
    /// The handler answers later; the final response follows on the same connection. Sent only
    /// to a [`Request::Call`] with `wait`, so a client that doesn't know it never sees it.
    Pending,
}

/// What kind of failure an error [`Response`] reports. A client acts on this, never on the text of
/// `message`.
///
/// On the wire, the code is kebab case. A client treats a code it doesn't know like
/// [`Unknown`](Self::Unknown): as an error of no particular kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    /// The `command` isn't one this shell knows, as with a shell older than the client.
    UnknownCommand,
    /// The line isn't a request: not JSON, too long, or a field of the wrong type.
    Malformed,
    /// No handler has the name a `call` gave.
    UnknownHandler,
    /// The arguments of a `call` or an `action` don't fit, or a request's selector is unusable.
    BadArguments,
    /// The handler ran and failed, or a deferred call's window went away.
    HandlerFailed,
    /// No window, namespace, element, global or action matches.
    NotFound,
    /// The request is valid and the shell won't do it now: `quit` while the session is locked.
    Refused,
    /// The request is answered only by a shell started with `ATRIA_TEST_MODE=1`.
    TestingOnly,
    /// A valid request the shell tried and couldn't carry out: a reload with errors in the config.
    Failed,
    /// The shell is stopping and answers nothing more.
    Stopping,
    /// No code, or one this client doesn't know.
    #[default]
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    /// Whether there is no code, or an unknown one.
    #[must_use]
    pub const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

/// Which elements a [`Request::Elements`] or [`Request::Activate`] means: those that match every
/// field that is set. On the wire the fields sit next to the request's own, and are left out when
/// unset.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Selector {
    /// Only the element whose `accessible-id` is exactly this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Only elements whose accessible label is exactly this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Only elements with this accessible role, in kebab case (`button`, `text-input`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl Selector {
    /// Whether no field is set, which selects every element.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.id.is_none() && self.label.is_none() && self.role.is_none()
    }
}

/// One accessible element of a window's Slint tree, as [`Request::Elements`] reports it. Geometry
/// is logical, relative to the window's surface.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Element {
    /// The window's layer-shell namespace.
    pub namespace: String,
    /// The output of a per-output window's instance; `None` for a single window.
    pub output: Option<String>,
    /// Slint's accessible role in kebab case: `button`, `text`, `text-input`, `list-item`, …
    pub role: String,
    /// `accessible-label`; empty when unset.
    pub label: String,
    /// `accessible-id`; empty when unset.
    pub id: String,
    /// `accessible-value`; empty when unset. A password field's is one bullet for each character.
    pub value: String,
    /// `accessible-description`; empty when unset.
    pub description: String,
    /// `accessible-placeholder-text`; empty when unset.
    pub placeholder: String,
    /// `accessible-enabled`; true when unset.
    pub enabled: bool,
    /// `accessible-checked`, only for an element that is checkable.
    pub checked: Option<bool>,
    /// Distance from the window's left edge; for an element in a popup, the popup's own origin
    /// where the compositor put it is added, so the point is in the window's surface either way.
    pub x: f64,
    /// Distance from the window's top edge; see `x` for popups.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
    /// The opacity the element draws with: its own times its parents'.
    pub opacity: f64,
    /// Whether the element is inside a `PopupWindow`.
    pub popup: bool,
}

/// What a [`Request::Tree`] answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tree {
    /// The windows asked for, in the order the config declares them.
    pub windows: Vec<TreeWindow>,
}

/// One window of a [`Tree`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TreeWindow {
    /// The window's layer-shell namespace.
    pub namespace: String,
    /// The output of a per-output window's instance; `None` for a single window.
    pub output: Option<String>,
    /// Whether the window is on screen. A hidden window has no `root`.
    pub shown: bool,
    /// The window's root element; left out on the wire when the window is hidden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<TreeNode>,
}

/// One element of a window's Slint tree. Geometry is logical, relative to the window's surface.
/// Text and accessible values are never part of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TreeNode {
    /// The element's type name: `Rectangle`, `HorizontalLayout`, a component's name.
    #[serde(rename = "type")]
    pub type_name: String,
    /// The types it inherits from, nearest first.
    pub bases: Vec<String>,
    /// The element's Slint `id`; left out on the wire when it has none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// `horizontal`, `vertical`, `grid` or `flexbox` for a layout; left out on the wire otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Distance from the window's left edge; for an element in a popup, the popup's own origin is
    /// added as for [`Element`].
    pub x: f64,
    /// Distance from the window's top edge; see `x` for popups.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
    /// The opacity the element draws with: its own times its parents'.
    pub opacity: f64,
    /// Whether no parent clips the element away: false for `visible: false` and for a hidden
    /// parent. An element outside the window's bounds is still true.
    pub visible: bool,
    /// Slint's accessible role in kebab case; left out on the wire when it has none.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// `accessible-label`; left out on the wire when unset. Also left out for a text, whose label
    /// defaults to its content, and for a text input, which may hold a password.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Whether the tree ends here though the element has children: it is nested too deep.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// The elements inside it, in tree order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<TreeNode>,
}

/// A request the shell refuses: why, and what to try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// What kind of failure.
    pub code: ErrorCode,
    /// Why, for a person to read.
    pub message: String,
    /// What to try, one short line each.
    pub hints: Vec<String>,
}

impl Refusal {
    /// A refusal without hints.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hints: Vec::new(),
        }
    }

    /// Adds a hint line.
    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hints.push(hint.into());
        self
    }
}

impl From<Refusal> for Response {
    fn from(
        Refusal {
            code,
            message,
            hints,
        }: Refusal,
    ) -> Self {
        Self::Error {
            code,
            message,
            hints,
        }
    }
}

/// What the running shell offers to `show`, `hide`, `toggle`, and `call`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// The IPC handlers, one for each window kind that declares one.
    pub handlers: Vec<Handler>,
    /// The windows that start hidden.
    pub windows: Vec<Window>,
}

/// An IPC handler: a public callback of a window kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handler {
    /// The callback's name.
    pub name: String,
    /// Its parameters, in order.
    pub parameters: Vec<Parameter>,
    /// The type it returns, `None` for nothing.
    pub returns: Option<String>,
    /// The window kind that declares it, as the config names it.
    pub window: String,
}

impl Handler {
    /// The call as `atria msg call` takes it: `volume-set <level: float>`, or `<float>` for a
    /// parameter without a name.
    #[must_use]
    pub fn usage(&self) -> String {
        let parameters = self
            .parameters
            .iter()
            .map(|parameter| match &parameter.name {
                Some(name) => format!("<{name}: {}>", parameter.ty),
                None => format!("<{}>", parameter.ty),
            });
        std::iter::once(self.name.clone())
            .chain(parameters)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A handler's parameter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parameter {
    /// Its name, when the config gives one.
    pub name: Option<String>,
    /// Its type: `string`, `int`, `float`, `bool`, or the Slint type's name for one a call can't
    /// pass.
    #[serde(rename = "type")]
    pub ty: String,
}

/// A window that starts hidden (`starts-hidden`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    /// Its layer-shell namespace, which `show`, `hide`, and `toggle` take.
    pub namespace: String,
    /// One window, or one on every output.
    pub instances: Instances,
    /// Whether it's shown.
    pub shown: bool,
    /// The outputs it exists on; empty for a single window.
    pub outputs: Vec<String>,
    /// The title of a normal window, whose namespace is its app id; `None` for any other. Left
    /// out on the wire when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// How many windows a kind makes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Instances {
    /// One window.
    #[default]
    Single,
    /// One window on every output.
    PerOutput,
}

/// What a window is on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceRole {
    /// A layer surface (`LayerWindow`).
    #[default]
    Layer,
    /// A lock surface (`LockWindow`).
    Lock,
    /// A window of the compositor's (`NormalWindow`).
    Normal,
    /// A `Logic`: never mapped, it counts as if shown.
    Logic,
}

impl Request {
    /// The `command` of every request, as it goes over the wire.
    const COMMANDS: [&str; 18] = [
        "reload",
        "quit",
        "version",
        "show",
        "hide",
        "toggle",
        "list",
        "stats",
        "status",
        "why",
        "log",
        "call",
        "action",
        "elements",
        "tree",
        "activate",
        "tap",
        "test-events",
    ];

    /// The error for a line that isn't a request: `unknown-command` when it's a JSON object whose
    /// `command` is text no request has, `malformed` otherwise.
    pub fn rejection(line: &[u8], error: &serde_json::Error) -> Response {
        let unknown = serde_json::from_slice::<serde_json::Value>(line)
            .ok()
            .and_then(|value| value.get("command")?.as_str().map(str::to_owned))
            .filter(|command| !Self::COMMANDS.contains(&command.as_str()));
        match unknown {
            Some(command) => Response::error(
                ErrorCode::UnknownCommand,
                format!("unknown command `{command}`"),
            ),
            None => Response::error(ErrorCode::Malformed, format!("malformed request: {error}")),
        }
    }

    /// The request as one line, newline included.
    pub fn to_line(&self) -> Vec<u8> {
        to_line(self)
    }

    /// Reads a request from one line.
    ///
    /// # Errors
    ///
    /// When the line isn't one.
    pub fn from_line(line: &[u8]) -> serde_json::Result<Self> {
        serde_json::from_slice(line)
    }
}

impl Response {
    /// Done, with what a handler returned when it returned a string.
    #[must_use]
    pub const fn value(value: Option<String>) -> Self {
        Self::Ok {
            value,
            listing: None,
            stats: None,
            elements: Vec::new(),
            services: Vec::new(),
            protocol: None,
            why: None,
            tree: None,
        }
    }

    /// Done, with the answer to a [`Request::Version`].
    #[must_use]
    pub const fn version(version: String) -> Self {
        Self::Ok {
            value: Some(version),
            listing: None,
            stats: None,
            elements: Vec::new(),
            services: Vec::new(),
            protocol: Some(PROTOCOL),
            why: None,
            tree: None,
        }
    }

    /// An error without hints.
    #[must_use]
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Refusal::new(code, message).into()
    }

    /// Done, with the answer to a [`Request::List`].
    #[must_use]
    pub const fn listing(listing: Listing) -> Self {
        Self::Ok {
            value: None,
            listing: Some(listing),
            stats: None,
            elements: Vec::new(),
            services: Vec::new(),
            protocol: None,
            why: None,
            tree: None,
        }
    }

    /// Done, with the answer to a [`Request::Stats`].
    #[must_use]
    pub fn stats(stats: Stats) -> Self {
        Self::Ok {
            value: None,
            listing: None,
            stats: Some(Box::new(stats)),
            elements: Vec::new(),
            services: Vec::new(),
            protocol: None,
            why: None,
            tree: None,
        }
    }

    /// Done, with the answer to a [`Request::Elements`].
    #[must_use]
    pub const fn elements(elements: Vec<Element>) -> Self {
        Self::Ok {
            value: None,
            listing: None,
            stats: None,
            elements,
            services: Vec::new(),
            protocol: None,
            why: None,
            tree: None,
        }
    }

    /// Done, with the answer to a [`Request::Status`].
    #[must_use]
    pub const fn status(services: Vec<Service>) -> Self {
        Self::Ok {
            value: None,
            listing: None,
            stats: None,
            elements: Vec::new(),
            services,
            protocol: None,
            why: None,
            tree: None,
        }
    }

    /// Done, with the answer to a [`Request::Why`].
    #[must_use]
    pub fn why(why: Why) -> Self {
        Self::Ok {
            value: None,
            listing: None,
            stats: None,
            elements: Vec::new(),
            services: Vec::new(),
            protocol: None,
            why: Some(Box::new(why)),
            tree: None,
        }
    }

    /// Done, with the answer to a [`Request::Tree`].
    #[must_use]
    pub fn tree(tree: Tree) -> Self {
        Self::Ok {
            value: None,
            listing: None,
            stats: None,
            elements: Vec::new(),
            services: Vec::new(),
            protocol: None,
            why: None,
            tree: Some(Box::new(tree)),
        }
    }

    /// The response as one line, newline included.
    pub fn to_line(&self) -> Vec<u8> {
        to_line(self)
    }

    /// Reads a response from one line.
    ///
    /// # Errors
    ///
    /// When the line isn't one.
    pub fn from_line(line: &[u8]) -> serde_json::Result<Self> {
        serde_json::from_slice(line)
    }
}

/// `message` as one line, newline included. JSON escapes the newlines inside strings, so a
/// message never spans lines.
fn to_line(message: &impl Serialize) -> Vec<u8> {
    #[expect(
        clippy::expect_used,
        reason = "invariant: serde_json fails only on maps with non-string keys and on Serialize \
                  impls that fail, and Request and Response have neither (tests: round trips)"
    )]
    let mut line = serde_json::to_vec(message).expect("Request and Response serialize");
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::{
        Anchors, Cache, CompiledSize, Config, Frames, Heap, Helper, HelperKind, Margins, Mark,
        Memory, Placement, PointerAt, Process, Service, Task, ThreadCpu, WhyWindow, WindowStats,
        WorkItem,
    };

    #[test]
    fn a_request_of_sixty_kilobytes_fits_a_line() {
        let line = Request::Call {
            name: "paste".into(),
            args: vec!["x".repeat(60 * 1024)],
            wait: false,
        }
        .to_line();
        assert!(u64::try_from(line.len()).unwrap() <= MAX_LINE);
    }

    #[test]
    fn a_selector_is_empty_until_any_field_is_set() {
        assert!(Selector::default().is_empty());
        for selector in [
            Selector {
                id: Some("a".into()),
                ..Selector::default()
            },
            Selector {
                label: Some("a".into()),
                ..Selector::default()
            },
            Selector {
                role: Some("a".into()),
                ..Selector::default()
            },
        ] {
            assert!(!selector.is_empty(), "{selector:?}");
        }
    }

    #[test]
    fn only_the_unknown_error_code_is_unknown() {
        assert!(ErrorCode::Unknown.is_unknown());
        assert!(ErrorCode::default().is_unknown());
        assert!(!ErrorCode::Failed.is_unknown());
        assert!(!ErrorCode::NotFound.is_unknown());
    }

    fn top_bar() -> Placement {
        Placement {
            anchors: Anchors {
                top: true,
                left: true,
                right: true,
                ..Anchors::default()
            },
            margins: Margins {
                top: 4,
                ..Margins::default()
            },
            exclusive_zone: 32,
        }
    }

    fn requests() -> Vec<Request> {
        vec![
            Request::Reload,
            Request::Quit,
            Request::Version,
            Request::List,
            Request::Stats,
            Request::Status,
            Request::Log,
            Request::Why {
                global: "Network".into(),
            },
            Request::Show {
                namespace: "switcher".into(),
                argument: String::new(),
                output: None,
            },
            Request::Show {
                namespace: "panel".into(),
                argument: "network".into(),
                output: Some("DP-1".into()),
            },
            Request::Hide {
                namespace: "switcher".into(),
                output: None,
            },
            Request::Hide {
                namespace: "panel".into(),
                output: Some("DP-1".into()),
            },
            Request::Toggle {
                namespace: "switcher".into(),
                output: None,
            },
            Request::Call {
                name: "notify".into(),
                args: vec!["two\nlines".into(), "-5".into(), String::new()],
                wait: false,
            },
            Request::Call {
                name: "ping".into(),
                args: vec![],
                wait: true,
            },
            Request::Action {
                global: "Network".into(),
                action: "reconnect".into(),
                args: vec!["a b".into()],
            },
            Request::Elements {
                namespace: "bar".into(),
                selector: Selector::default(),
                output: None,
            },
            Request::Elements {
                namespace: "bar".into(),
                selector: Selector {
                    id: Some("answer-field".into()),
                    label: Some("answer".into()),
                    role: Some("text-input".into()),
                },
                output: Some("eDP-1".into()),
            },
            Request::Tree {
                namespace: None,
                output: None,
            },
            Request::Tree {
                namespace: Some("bar".into()),
                output: Some("eDP-1".into()),
            },
            Request::Activate {
                namespace: "bar".into(),
                selector: Selector {
                    label: Some("OK".into()),
                    ..Selector::default()
                },
                output: None,
            },
            Request::Tap {
                namespace: "bar".into(),
                x: 10,
                y: 4,
            },
            Request::TestEvents { after: 7 },
        ]
    }

    fn command(request: &Request) -> String {
        let value = serde_json::to_value(request).unwrap();
        value["command"].as_str().unwrap().to_owned()
    }

    #[test]
    #[ignore = "needs docs/guide/reference/ipc.md"]
    fn the_reference_page_is_what_the_protocol_parses() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/guide/reference/ipc.md");
        let page = std::fs::read_to_string(path).unwrap();
        // a blank line inside the table ends it, and the rows after it render as a paragraph
        let table: String = page
            .lines()
            .skip_while(|line| !line.starts_with("| `command` |"))
            .take_while(|line| line.starts_with('|'))
            .collect::<Vec<_>>()
            .join("\n");
        for request in requests() {
            let name = command(&request);
            assert!(
                table.contains(&format!("| `{name}` |")),
                "ipc.md's requests table has no row for `{name}`"
            );
        }
        let mut lines = 0;
        for line in page.lines() {
            if let Some(json) = line.strip_prefix("→ ") {
                // a request may leave out what has a default, so only that it parses is checked
                serde_json::from_str::<Request>(json).unwrap();
                lines += 1;
            } else if let Some(json) = line.strip_prefix("← ") {
                let response: Response = serde_json::from_str(json).unwrap();
                assert_eq!(
                    serde_json::to_value(&response).unwrap(),
                    serde_json::from_str::<serde_json::Value>(json).unwrap(),
                    "{json}"
                );
                lines += 1;
            }
        }
        assert!(lines > 0);
    }

    fn listing() -> Listing {
        Listing {
            handlers: vec![Handler {
                name: "volume-set".into(),
                parameters: vec![Parameter {
                    name: Some("level".into()),
                    ty: "float".into(),
                }],
                returns: Some("string".into()),
                window: "Bar".into(),
            }],
            windows: vec![Window {
                namespace: "switcher".into(),
                instances: Instances::PerOutput,
                shown: false,
                outputs: vec!["eDP-1".into()],
                title: None,
            }],
        }
    }

    fn helpers() -> Vec<Helper> {
        vec![Helper {
            name: "hyprctl clients -j".into(),
            kind: HelperKind::Source,
            runs: 30,
            running: 1,
            lines: 30,
            cpu_us: 120_000,
        }]
    }

    fn caches() -> Vec<Cache> {
        vec![Cache {
            name: "icons".into(),
            entries: 40,
            bytes: Some(1 << 20),
        }]
    }

    fn stats() -> Stats {
        Stats {
            process: Process {
                uptime_ms: 61_000,
                memory: Memory {
                    pss: 110 << 20,
                    rss_anon: 90 << 20,
                    heap_mapping: 62 << 20,
                    ..Memory::default()
                },
                heap: Heap {
                    in_use: 31 << 20,
                    free: 24 << 20,
                },
                threads: 7,
                cpu_ms: 1840,
                voluntary_switches: 4210,
                involuntary_switches: 38,
                thread_cpu: vec![ThreadCpu {
                    name: "services".into(),
                    threads: 1,
                    cpu_us: 52_000,
                }],
            },
            config: Config {
                loads: 2,
                compile_ms: 203,
                after_trim: Mark {
                    heap: Heap {
                        in_use: 31 << 20,
                        free: 1 << 20,
                    },
                    rss_anon: 80 << 20,
                },
                size: CompiledSize {
                    components: 120,
                    items: 4100,
                    ..CompiledSize::default()
                },
                ..Config::default()
            },
            windows: vec![WindowStats {
                namespace: "bar".into(),
                kind: "Bar".into(),
                instances: Instances::PerOutput,
                output: Some("eDP-1".into()),
                shown: true,
                width: 1920,
                height: 32,
                scale_milli: 1500,
                creation_heap: Some(-2_700_000),
                frames: Frames {
                    drawn: 12,
                    mean_us: 900,
                    max_us: 2100,
                    last_minute: 12,
                },
                demand: vec!["Network.traffic".into()],
                first_frame_ms: Some(147),
                last_frame_ns: Some(123_456_789_012),
                pointer: Some(PointerAt { x: 12.5, y: 3.0 }),
                placement: Some(top_bar()),
                shown_frame_ns: Some(123_456_999_999),
                ..WindowStats::default()
            }],
            services: vec![Service {
                global: "Network".into(),
                available: Some(true),
                unavailable_reason: String::new(),
                snapshots: 5,
                last_snapshot_ms_ago: Some(1200),
                demand: vec!["traffic".into()],
                demanded_by: vec!["bar@eDP-1".into()],
                apply_us: 640,
                apply_max_us: 210,
                running: true,
                wanted: true,
                since_ms_ago: Some(3000),
                restarts: 2,
                last_error: "connecting: no owner for org.freedesktop.NetworkManager".into(),
                waiting_for: String::new(),
            }],
            tasks: vec![Task {
                name: "network".into(),
                globals: vec!["Network".into()],
                polls: 31,
                poll_us: 4200,
                poll_max_us: 900,
                jobs: 2,
                job_wall_us: 100_000,
                job_wall_max_us: 55_000,
                job_cpu_us: 22_000,
                job_cpu_max_us: 11_000,
                ..Task::default()
            }],
            helpers: helpers(),
            caches: caches(),
        }
    }

    fn why() -> Why {
        Why {
            global: "Network".into(),
            service: "network".into(),
            running: true,
            reason: "a loaded window references it".into(),
            referenced_by: vec!["Bar".into(), "Panel".into()],
            windows: vec![WhyWindow {
                window: "bar@eDP-1".into(),
                reads: vec!["access-points".into()],
                asks: vec!["traffic(\"wlan0\")".into()],
                places: vec![],
            }],
            work: vec![WorkItem {
                item: "scan".into(),
                state: "running".into(),
            }],
        }
    }

    /// A new request and answer: their spelling on the wire is public interface.
    #[test]
    fn the_why_request_and_answer_have_a_stable_wire_format() {
        assert_eq!(
            String::from_utf8(
                Request::Why {
                    global: "Network".into()
                }
                .to_line()
            )
            .unwrap(),
            "{\"command\":\"why\",\"global\":\"Network\"}\n"
        );
        let wire = String::from_utf8(Response::why(why()).to_line()).unwrap();
        assert_eq!(
            wire,
            "{\"status\":\"ok\",\"why\":{\"global\":\"Network\",\"service\":\"network\",\"running\":true,\
             \"reason\":\"a loaded window references it\",\"referenced_by\":[\"Bar\",\"Panel\"],\
             \"windows\":[{\"window\":\"bar@eDP-1\",\"reads\":[\"access-points\"],\
             \"asks\":[\"traffic(\\\"wlan0\\\")\"],\"places\":[]}],\
             \"work\":[{\"item\":\"scan\",\"state\":\"running\"}]}}\n"
        );
    }

    fn element() -> Element {
        Element {
            namespace: "calculator".into(),
            output: Some("eDP-1".into()),
            role: "text-input".into(),
            label: "answer".into(),
            id: "answer-field".into(),
            value: "42".into(),
            placeholder: "type".into(),
            enabled: true,
            checked: Some(false),
            x: 4.5,
            y: 8.0,
            width: 100.0,
            height: 20.0,
            opacity: 1.0,
            ..Element::default()
        }
    }

    fn responses() -> Vec<Response> {
        vec![
            Response::Pending,
            Response::value(None),
            Response::value(Some("two\nlines \"quoted\"".into())),
            Response::value(Some(String::new())),
            Response::listing(listing()),
            Response::stats(stats()),
            Response::elements(vec![element()]),
            Response::status(stats().services),
            Response::why(why()),
            Response::version("0.1.0".into()),
            Response::error(ErrorCode::NotFound, "no window \"x\""),
            Response::error(ErrorCode::Unknown, "no code"),
            Response::Error {
                code: ErrorCode::UnknownHandler,
                message: "no handler".into(),
                hints: vec!["did you mean `a`?".into(), "run it".into()],
            },
        ]
    }

    #[test]
    fn requests_round_trip_on_one_line() {
        for request in requests() {
            let line = request.to_line();
            assert_eq!(
                line.iter().position(|&byte| byte == b'\n'),
                Some(line.len() - 1)
            );
            assert_eq!(line.last(), Some(&b'\n'));
            assert_eq!(Request::from_line(&line).unwrap(), request);
        }
    }

    #[test]
    fn responses_round_trip_on_one_line() {
        for response in responses() {
            let line = response.to_line();
            assert_eq!(
                line.iter().position(|&byte| byte == b'\n'),
                Some(line.len() - 1)
            );
            assert_eq!(Response::from_line(&line).unwrap(), response);
        }
    }

    /// The wire format is public interface: these are the examples docs/architecture.md shows.
    #[test]
    fn the_wire_format_is_stable() {
        let wire = |line: Vec<u8>| String::from_utf8(line).unwrap();
        assert_eq!(
            wire(Request::Reload.to_line()),
            "{\"command\":\"reload\"}\n"
        );
        assert_eq!(
            wire(
                Request::Toggle {
                    namespace: "switcher".into(),
                    output: None,
                }
                .to_line()
            ),
            "{\"command\":\"toggle\",\"namespace\":\"switcher\"}\n"
        );
        assert_eq!(
            wire(
                Request::Show {
                    namespace: "panel".into(),
                    argument: String::new(),
                    output: Some("DP-1".into()),
                }
                .to_line()
            ),
            "{\"command\":\"show\",\"namespace\":\"panel\",\"output\":\"DP-1\"}\n"
        );
        assert_eq!(
            wire(
                Request::Call {
                    name: "volume".into(),
                    args: vec!["up".into(), "5".into()],
                    wait: false,
                }
                .to_line()
            ),
            "{\"command\":\"call\",\"name\":\"volume\",\"args\":[\"up\",\"5\"]}\n"
        );
        assert_eq!(
            wire(Response::value(None).to_line()),
            "{\"status\":\"ok\"}\n"
        );
        assert_eq!(
            wire(Response::value(Some("42".into())).to_line()),
            "{\"status\":\"ok\",\"value\":\"42\"}\n"
        );
        assert_eq!(
            wire(Response::error(ErrorCode::UnknownHandler, "no such handler").to_line()),
            "{\"status\":\"error\",\"code\":\"unknown-handler\",\"message\":\"no such handler\"}\n"
        );
        assert_eq!(
            wire(Request::Version.to_line()),
            "{\"command\":\"version\"}\n"
        );
        assert_eq!(
            wire(Response::version("0.1.0".into()).to_line()),
            "{\"status\":\"ok\",\"value\":\"0.1.0\",\"protocol\":1}\n"
        );
    }

    /// The codes are public interface: each one's spelling on the wire.
    #[test]
    fn the_error_codes_are_stable() {
        for (code, name) in [
            (ErrorCode::UnknownCommand, "unknown-command"),
            (ErrorCode::Malformed, "malformed"),
            (ErrorCode::UnknownHandler, "unknown-handler"),
            (ErrorCode::BadArguments, "bad-arguments"),
            (ErrorCode::HandlerFailed, "handler-failed"),
            (ErrorCode::NotFound, "not-found"),
            (ErrorCode::Refused, "refused"),
            (ErrorCode::TestingOnly, "testing-only"),
            (ErrorCode::Failed, "failed"),
            (ErrorCode::Stopping, "stopping"),
        ] {
            let wire = serde_json::to_string(&code).unwrap();
            assert_eq!(wire, format!("\"{name}\""));
            assert_eq!(serde_json::from_str::<ErrorCode>(&wire).unwrap(), code);
        }
    }

    /// A shell newer than this client may send a code this client doesn't know.
    #[test]
    fn an_unknown_error_code_parses_as_no_code() {
        let response = Response::from_line(
            br#"{"status":"error","code":"rate-limited","message":"slow down"}"#,
        )
        .unwrap();
        assert_eq!(response, Response::error(ErrorCode::Unknown, "slow down"));
    }

    #[test]
    fn every_request_is_in_the_command_list() {
        let mut named: Vec<String> = requests().iter().map(command).collect();
        named.sort_unstable();
        named.dedup();
        let mut listed: Vec<&str> = Request::COMMANDS.to_vec();
        listed.sort_unstable();
        assert_eq!(named, listed);
    }

    /// A value and an error response without a code parse.
    #[test]
    fn responses_from_older_shells_parse() {
        assert_eq!(
            Response::from_line(br#"{"status":"ok","value":"42"}"#).unwrap(),
            Response::value(Some("42".into()))
        );
        assert_eq!(
            Response::from_line(br#"{"status":"error","message":"no"}"#).unwrap(),
            Response::error(ErrorCode::Unknown, "no")
        );
    }

    #[test]
    fn the_listing_has_a_stable_wire_format() {
        let wire = String::from_utf8(Response::listing(listing()).to_line()).unwrap();
        assert_eq!(
            wire,
            concat!(
                r#"{"status":"ok","listing":{"handlers":[{"name":"volume-set","parameters":"#,
                r#"[{"name":"level","type":"float"}],"returns":"string","window":"Bar"}],"#,
                r#""windows":[{"namespace":"switcher","instances":"per-output","shown":false,"#,
                r#""outputs":["eDP-1"]}]}}"#,
                "\n"
            )
        );
        assert_eq!(
            String::from_utf8(Request::List.to_line()).unwrap(),
            "{\"command\":\"list\"}\n"
        );
    }

    #[test]
    fn the_status_request_and_answer_have_a_stable_wire_format() {
        assert_eq!(
            String::from_utf8(Request::Status.to_line()).unwrap(),
            "{\"command\":\"status\"}\n"
        );
        let service = Service {
            global: "Network".into(),
            running: true,
            wanted: true,
            restarts: 1,
            last_error: "no owner".into(),
            ..Service::default()
        };
        let wire = String::from_utf8(Response::status(vec![service]).to_line()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&wire).unwrap();
        let first = &parsed["services"][0];
        assert_eq!(parsed["status"], "ok");
        assert_eq!(first["global"], "Network");
        assert_eq!(first["running"], true);
        assert_eq!(first["restarts"], 1);
        assert_eq!(first["last_error"], "no owner");
        assert!(first["since_ms_ago"].is_null());
    }

    #[test]
    fn the_stats_request_and_answer_have_a_stable_wire_format() {
        assert_eq!(
            String::from_utf8(Request::Stats.to_line()).unwrap(),
            "{\"command\":\"stats\"}\n"
        );
        let line = Response::Ok {
            elements: Vec::new(),
            services: Vec::new(),
            value: None,
            listing: None,
            protocol: None,
            why: None,
            tree: None,
            stats: Some(Box::new(Stats {
                services: vec![Service {
                    global: "Clock".into(),
                    available: Some(true),
                    snapshots: 3,
                    ..Service::default()
                }],
                ..Stats::default()
            })),
        }
        .to_line();
        let wire = String::from_utf8(line).unwrap();
        assert!(wire.starts_with("{\"status\":\"ok\",\"stats\":{\"process\":{\"uptime_ms\":0,"));
        assert!(wire.contains(
            "\"services\":[{\"global\":\"Clock\",\"available\":true,\"unavailable_reason\":\"\",\"snapshots\":3,\
             \"last_snapshot_ms_ago\":null,\"demand\":[],\"demanded_by\":[],\"apply_us\":0,\"apply_max_us\":0,\
             \"running\":false,\"wanted\":false,\"since_ms_ago\":null,\"restarts\":0,\"last_error\":\"\",\
             \"waiting_for\":\"\"}],\"tasks\":[]"
        ));
    }

    /// A shell with fewer numbers than this client knows still answers in a form it reads.
    #[test]
    fn stats_with_fields_left_out_parse() {
        let response = Response::from_line(
            br#"{"status":"ok","stats":{"process":{"threads":3},"windows":[{"namespace":"bar"}],"future":1}}"#,
        )
        .unwrap();
        let Response::Ok {
            stats: Some(stats), ..
        } = response
        else {
            panic!("no stats");
        };
        assert_eq!(stats.process.threads, 3);
        assert_eq!(stats.process.memory, Memory::default());
        assert_eq!(stats.windows[0].namespace, "bar");
        assert_eq!(stats.windows[0].instances, Instances::Single);
        assert_eq!(stats.windows[0].first_frame_ms, None);
        assert_eq!(stats.windows[0].last_frame_ns, None);
        assert_eq!(stats.windows[0].pointer, None);
        assert_eq!(stats.windows[0].placement, None);
        assert_eq!(stats.windows[0].shown_frame_ns, None);
        assert_eq!(stats.services.len(), 0);
        assert_eq!(stats.tasks.len(), 0);
        assert_eq!(stats.process.thread_cpu.len(), 0);
    }

    /// A client that doesn't know the per-service costs ignores them.
    #[test]
    fn an_old_client_ignores_the_per_service_costs() {
        #[derive(Debug, serde::Deserialize)]
        struct OldService {
            global: String,
            snapshots: u64,
        }
        #[derive(Debug, serde::Deserialize)]
        struct OldStats {
            services: Vec<OldService>,
        }
        let wire = serde_json::to_string(&stats()).unwrap();
        let old: OldStats = serde_json::from_str(&wire).unwrap();
        assert_eq!(old.services[0].global, "Network");
        assert_eq!(old.services[0].snapshots, 5);
    }

    #[test]
    fn a_tree_leaves_out_what_is_unset_and_round_trips() {
        assert_eq!(
            Request::Tree {
                namespace: None,
                output: None
            }
            .to_line(),
            b"{\"command\":\"tree\"}\n"
        );
        let tree = Tree {
            windows: vec![
                TreeWindow {
                    namespace: "bar".into(),
                    shown: true,
                    root: Some(TreeNode {
                        type_name: "Bar".into(),
                        opacity: 1.0,
                        visible: true,
                        children: vec![TreeNode {
                            type_name: "HorizontalLayout".into(),
                            layout: Some("horizontal".into()),
                            id: "row".into(),
                            ..TreeNode::default()
                        }],
                        ..TreeNode::default()
                    }),
                    ..TreeWindow::default()
                },
                TreeWindow {
                    namespace: "menu".into(),
                    ..TreeWindow::default()
                },
            ],
        };
        let wire = String::from_utf8(Response::tree(tree.clone()).to_line()).unwrap();
        assert!(
            wire.contains(
                r#""type":"HorizontalLayout","bases":[],"id":"row","layout":"horizontal""#
            )
        );
        assert!(wire.contains(r#"{"namespace":"menu","output":null,"shown":false}"#));
        assert_eq!(
            Response::from_line(wire.as_bytes()).unwrap(),
            Response::tree(tree)
        );
    }

    #[test]
    fn element_requests_leave_out_what_is_unset() {
        assert_eq!(
            Request::Elements {
                namespace: "bar".into(),
                selector: Selector::default(),
                output: None
            }
            .to_line(),
            b"{\"command\":\"elements\",\"namespace\":\"bar\"}\n"
        );
        assert_eq!(
            Request::from_line(br#"{"command":"activate","namespace":"bar","label":"OK"}"#)
                .unwrap(),
            Request::Activate {
                namespace: "bar".into(),
                selector: Selector {
                    label: Some("OK".into()),
                    ..Selector::default()
                },
                output: None
            }
        );
        assert_eq!(
            Request::Activate {
                namespace: "bar".into(),
                selector: Selector {
                    id: Some("ok".into()),
                    ..Selector::default()
                },
                output: None
            }
            .to_line(),
            b"{\"command\":\"activate\",\"namespace\":\"bar\",\"id\":\"ok\"}\n"
        );
    }

    #[test]
    fn usage_names_the_parameters() {
        let mut handler = listing().handlers.remove(0);
        assert_eq!(handler.usage(), "volume-set <level: float>");
        handler.parameters.push(Parameter {
            name: None,
            ty: "bool".into(),
        });
        assert_eq!(handler.usage(), "volume-set <level: float> <bool>");
        handler.parameters.clear();
        assert_eq!(handler.usage(), "volume-set");
    }

    #[test]
    fn what_clients_may_leave_out() {
        assert_eq!(
            Request::from_line(br#"{"command":"call","name":"ping"}"#).unwrap(),
            Request::Call {
                name: "ping".into(),
                args: vec![],
                wait: false,
            }
        );
        assert_eq!(
            Request::from_line(b" {\"namespace\":\"bar\", \"command\":\"show\", \"extra\":1}\r\n")
                .unwrap(),
            Request::Show {
                namespace: "bar".into(),
                argument: String::new(),
                output: None,
            }
        );
    }

    #[test]
    fn waiting_is_on_the_wire_only_when_asked_for() {
        let call = |wait| {
            String::from_utf8(
                Request::Call {
                    name: "pick".into(),
                    args: vec![],
                    wait,
                }
                .to_line(),
            )
            .unwrap()
        };
        assert_eq!(
            call(false),
            "{\"command\":\"call\",\"name\":\"pick\",\"args\":[]}\n"
        );
        assert_eq!(
            call(true),
            "{\"command\":\"call\",\"name\":\"pick\",\"args\":[],\"wait\":true}\n"
        );
        assert_eq!(Response::Pending.to_line(), b"{\"status\":\"pending\"}\n");
    }

    #[test]
    fn malformed_lines_are_errors() {
        for line in [
            &b""[..],
            b"\n",
            b"reload",
            b"{\"command\":\"relaod\"}",
            b"{\"command\":\"show\"}",
            b"{\"command\":\"call\",\"name\":7}",
            b"{\"command\":\"reload\"} {\"command\":\"quit\"}",
            b"{\"namespace\":\"bar\"}",
            b"\xff\xfe",
        ] {
            assert!(Request::from_line(line).is_err(), "{line:?}");
        }
        assert!(Response::from_line(b"{\"status\":\"maybe\"}").is_err());
        assert!(Response::from_line(b"{\"status\":\"error\"}").is_err());
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::option;
    use proptest::prelude::*;

    use super::*;

    fn text() -> impl Strategy<Value = String> {
        "\\PC{0,20}"
    }

    fn selector() -> impl Strategy<Value = Selector> {
        (option::of(text()), option::of(text()), option::of(text()))
            .prop_map(|(id, label, role)| Selector { id, label, role })
    }

    fn requests() -> impl Strategy<Value = Request> {
        prop_oneof![
            Just(Request::Reload),
            Just(Request::Quit),
            Just(Request::Version),
            Just(Request::List),
            Just(Request::Stats),
            Just(Request::Status),
            Just(Request::Log),
            text().prop_map(|global| Request::Why { global }),
            (text(), text(), option::of(text())).prop_map(|(namespace, argument, output)| {
                Request::Show {
                    namespace,
                    argument,
                    output,
                }
            }),
            (text(), option::of(text()))
                .prop_map(|(namespace, output)| Request::Hide { namespace, output }),
            (text(), option::of(text()))
                .prop_map(|(namespace, output)| Request::Toggle { namespace, output }),
            (text(), vec(text(), 0..4), any::<bool>())
                .prop_map(|(name, args, wait)| Request::Call { name, args, wait }),
            (text(), text(), vec(text(), 0..3)).prop_map(|(global, action, args)| {
                Request::Action {
                    global,
                    action,
                    args,
                }
            }),
            (text(), selector(), option::of(text())).prop_map(|(namespace, selector, output)| {
                Request::Elements {
                    namespace,
                    selector,
                    output,
                }
            }),
            (text(), selector(), option::of(text())).prop_map(|(namespace, selector, output)| {
                Request::Activate {
                    namespace,
                    selector,
                    output,
                }
            }),
            (text(), any::<i32>(), any::<i32>()).prop_map(|(namespace, x, y)| Request::Tap {
                namespace,
                x,
                y
            }),
            (option::of(text()), option::of(text()))
                .prop_map(|(namespace, output)| Request::Tree { namespace, output }),
            any::<u64>().prop_map(|after| Request::TestEvents { after }),
        ]
    }

    fn element() -> impl Strategy<Value = Element> {
        // quarters are exact in binary: serde_json without `float_roundtrip` reads other values
        // one ulp off
        let geometry = (-4_000_000_i32..4_000_000).prop_map(|quarters| f64::from(quarters) / 4.0);
        (
            (text(), option::of(text()), text(), text(), text()),
            (text(), text(), any::<bool>(), option::of(any::<bool>())),
            (
                geometry.clone(),
                geometry.clone(),
                geometry.clone(),
                geometry,
                (0_u8..=4).prop_map(|quarters| f64::from(quarters) / 4.0),
            ),
            any::<bool>(),
        )
            .prop_map(
                |(
                    (namespace, output, role, label, id),
                    (value, description, enabled, checked),
                    (x, y, width, height, opacity),
                    popup,
                )| Element {
                    namespace,
                    output,
                    role,
                    label,
                    id,
                    value,
                    description,
                    placeholder: String::new(),
                    enabled,
                    checked,
                    x,
                    y,
                    width,
                    height,
                    opacity,
                    popup,
                },
            )
    }

    fn error_code() -> impl Strategy<Value = ErrorCode> {
        prop_oneof![
            Just(ErrorCode::UnknownCommand),
            Just(ErrorCode::Malformed),
            Just(ErrorCode::UnknownHandler),
            Just(ErrorCode::BadArguments),
            Just(ErrorCode::HandlerFailed),
            Just(ErrorCode::NotFound),
            Just(ErrorCode::Refused),
            Just(ErrorCode::TestingOnly),
            Just(ErrorCode::Failed),
            Just(ErrorCode::Stopping),
            Just(ErrorCode::Unknown),
        ]
    }

    fn responses() -> impl Strategy<Value = Response> {
        prop_oneof![
            Just(Response::Pending),
            option::of(text()).prop_map(Response::value),
            (text(), any::<u32>()).prop_map(|(version, protocol)| {
                match Response::version(version) {
                    Response::Ok { value, .. } => Response::Ok {
                        value,
                        listing: None,
                        stats: None,
                        elements: Vec::new(),
                        services: Vec::new(),
                        protocol: Some(protocol),
                        why: None,
                        tree: None,
                    },
                    other => other,
                }
            }),
            vec(element(), 0..3).prop_map(Response::elements),
            (error_code(), text(), vec(text(), 0..3)).prop_map(|(code, message, hints)| {
                Response::Error {
                    code,
                    message,
                    hints,
                }
            }),
        ]
    }

    proptest! {
        #[test]
        fn a_request_reads_back_from_its_line(request in requests()) {
            let line = request.to_line();
            prop_assert_eq!(line.last(), Some(&b'\n'));
            prop_assert_eq!(line.split(|byte| *byte == b'\n').count(), 2);
            prop_assert_eq!(Request::from_line(&line).unwrap(), request);
        }

        #[test]
        fn a_response_reads_back_from_its_line(response in responses()) {
            let line = response.to_line();
            prop_assert_eq!(line.split(|byte| *byte == b'\n').count(), 2);
            prop_assert_eq!(Response::from_line(&line).unwrap(), response);
        }

        #[test]
        fn a_line_of_any_bytes_is_read_or_refused_without_panicking(
            line in prop_oneof![vec(any::<u8>(), 0..3), vec(any::<u8>(), 0..256)],
        ) {
            if let Err(error) = Request::from_line(&line) {
                drop(Request::rejection(&line, &error));
            }
            drop(Response::from_line(&line));
        }

        #[test]
        fn a_line_that_is_not_a_request_is_refused_with_the_code_that_says_why(
            command in prop_oneof![text(), proptest::sample::select(Request::COMMANDS.to_vec()).prop_map(str::to_owned)],
        ) {
            let line = serde_json::json!({ "command": command }).to_string().into_bytes();
            if let Err(error) = Request::from_line(&line) {
                let expected = if Request::COMMANDS.contains(&command.as_str()) {
                    ErrorCode::Malformed
                } else {
                    ErrorCode::UnknownCommand
                };
                let Response::Error { code, .. } = Request::rejection(&line, &error) else {
                    return Err(TestCaseError::fail("not an error"));
                };
                prop_assert_eq!(code, expected);
            }
        }
    }
}
