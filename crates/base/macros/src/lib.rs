//! The derives and `#[failure_reason]` of a service's definition. `atria-core`'s `definition`
//! module re-exports them, so a service crate depends on core only. Generated code names
//! `::atria_core`.
//!
//! - `Shape`: a struct, unit enum or newtype that crosses to a config.
//! - `View`: a global's properties.
//! - `Action`: an action and its Slint callback.
//! - `Query`: a query with arguments and its answer type.
//! - `Activity`: an element a window places, with joined parameters.
//! - `Event`: a handler a window declares.
//! - `FailureReason`, `#[failure_reason]`: a global's reasons, after the shared ones.
//!
//! A view, action, query, activity or event needs a `///` doc comment, and so does each field of a
//! shape, view or activity: the generated file carries them. A shape's own doc and its variants'
//! docs reach the generated file too, though nothing checks them.

mod action;
mod activity;
mod attrs;
mod event;
mod fields;
mod query;
mod reason;
mod shape;
mod view;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derives `Shape` for a struct with named fields, an enum of unit variants, or a tuple struct of
/// one field marked `#[shape(transparent)]`.
///
/// The Slint type is named after the Rust one; `#[shape(name = "SlintName")]` names it otherwise.
/// Every field needs a `///` doc comment. A field takes `rename = "…"`, `note = "…"` (a `//` line
/// above it in the generated file) and, on an `Option<T>`, `has_doc = "…"` for its `has-<field>`
/// field. A variant takes `rename = "…"`. An enum is also an `AttemptTarget`.
#[proc_macro_derive(Shape, attributes(shape))]
pub fn derive_shape(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    shape::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `FailureReason` for an enum of unit variants that starts with the six shared reasons
/// (`Failed`, `Unavailable`, `NotFound`, `NotAllowed`, `TimedOut`, `Invalid`, in this order) and
/// whose Slint name, the Rust one unless `#[shape(name)]` says otherwise, ends in
/// `FailureReason` (`<Global>FailureReason`): the reason type of a service's attempts. It adds no
/// derives; `#[failure_reason]` writes the shared variants and the derives.
#[proc_macro_derive(FailureReason)]
pub fn derive_failure_reason(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    reason::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Makes an enum of a service's own variants into its failure reason: puts the six shared
/// variants first (`Failed`, `Unavailable`, `NotFound`, `NotAllowed`, `TimedOut`, `Invalid`),
/// each with a standard doc, and derives `Debug`, `Clone`, `Copy`, `Default` (`Failed`),
/// `PartialEq`, `Eq`, `Shape` and `FailureReason`. The enum is named `<Global>FailureReason`.
/// `failed = "…"`, `unavailable = "…"`, `not_found = "…"`, `not_allowed = "…"`,
/// `timed_out = "…"` and `invalid = "…"` word a shared variant's doc for the service.
#[proc_macro_attribute]
pub fn failure_reason(arguments: TokenStream, item: TokenStream) -> TokenStream {
    reason::attribute(arguments.into(), item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `View` for a struct with named fields: the global's properties, a field each, with an
/// `Option<T>` field's `has-…` before it.
///
/// The view takes `#[view(global = "Name")]` (required), `availability` (`available` and
/// `availability` first; `availability = "Backend"` also writes the doc "Whether the service
/// reaches Backend; the rest is empty while it doesn't."), `available_doc = "…"` for another doc,
/// `needed` (the runtime always runs the global) or `needed_with = "Kind"` (while the config has a
/// window of that kind), where it otherwise runs only while a window references it, and
/// `context = <Type>` for what its projection gets besides the state (`()` by default). A field
/// takes:
/// - `rename = "…"`, and `has_doc = "…"` on an `Option`;
/// - on a `Vec` of structs, `key = <row field>` (rows matched by that field) or `by_position`;
/// - `long`: a list that can grow long;
/// - `rate = "2s"`: read every 2 s while a counting window reads it, with the rate ask
///   `<field>-every(interval)` for any other interval;
/// - `watched`: read only while a counting window reads it;
/// - `from = <field>`: a copy of that `watched` field, which a read of this one counts for;
/// - `activity = <Type>`: filled only while a counting window places that `Activity`'s element,
///   which `atria check` tells a config that reads the field without one.
///
/// A rate-driven or watched field has an associated constant, the field's name in upper case,
/// for `Needs::reads` and `Needs::rate`.
#[proc_macro_derive(View, attributes(view))]
pub fn derive_view(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    view::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `ActionType` and `Callback` for a struct: an action, and its Slint callback, named
/// after the type in kebab case (`ConnectAccessPoint` is `connect-access-point(id: string, …)`),
/// with the fields as its arguments.
///
/// Every action says what it does, as `#[action(…)]` on the struct:
/// - `setter` (it wants a value: a newer call for the same target replaces one that waits) or
///   `command` (it does something once), one of the two;
/// - `repeat` (a `command` only): every call is sent, though one is in flight;
/// - `no_wait` (a `command` only): refused at once while the service is unavailable, never queued;
///   required for a `Secret` field;
/// - `activates`: the window asks for an xdg-activation token first, which the field marked
///   `#[action(token)]`, an `Option<String>`, holds;
/// - `window_point`: the `length` fields `x` and `y` are a point in the calling window, which the
///   runtime turns into the compositor's layout coordinates;
/// - `attempt`: the global gets `<name>-attempt(target)`; with `target = <field>`,
///   `target = (<fields>)` or `target = none`, which a setter and an action with an attempt say;
/// - `reports = <Action>` (a `command` only): the action has no attempt of its own and reports
///   through that action's, of the same global, whose target fields it has by name.
#[proc_macro_derive(Action, attributes(action))]
pub fn derive_action(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    action::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Query` for a struct: a pure callback named after the type in kebab case, with the
/// fields as its arguments and `#[query(answer = <Type>)]` as its answer, which is a `Shape` and
/// `Default`. With `attempt` it also gets `<name>-attempt(…)`. An `f32` field marked
/// `#[query(window_scale)]` is no argument: the runtime fills it with the scale of the window
/// whose binding calls the query, so the same call in windows of two scales is two queries.
#[proc_macro_derive(Query, attributes(query))]
pub fn derive_query(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    query::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Activity` for a struct, which is `Default`: the element of the type's name, with the
/// fields as its parameters. Each field takes `#[join(min)]`, `#[join(max)]`, `#[join(union)]`
/// (a `Vec`) or `#[join(any)]` (a `bool`), and a doc comment. `#[activity(logic)]` marks a server
/// or an agent, placed only in `Logic` windows.
#[proc_macro_derive(Activity, attributes(activity, join))]
pub fn derive_activity(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    activity::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `Event` for a struct: the handler `<global>-<event>`, the event being the type's name
/// in kebab case, with the fields as its arguments, which may be any `Shape`. `#[event(reply)]`
/// delivers it to the window that last called an action of the global, as a menu that answers
/// the window that opened it needs; `#[event(input)]` marks someone's input at a device, which
/// only lock windows hear while locked.
#[proc_macro_derive(Event, attributes(event))]
pub fn derive_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    event::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
