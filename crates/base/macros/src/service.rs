//! `#[service]`: the actor's impl block, with its action handlers, made into the actor and its
//! definition with one global or several.

use proc_macro2::TokenStream;
use quote::{ToTokens, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{
    Expr, FnArg, GenericArgument, ImplItem, ImplItemFn, ItemImpl, LitStr, Meta, Path,
    PathArguments, ReturnType, Type, TypeParamBound,
};

use crate::attrs;

const SIGNATURE: &str = "an `#[action]` takes `(&mut self, <Action>, &mut Ctx<Self>)`, or \
                         `(&mut self, <Action>)` when it needs no context";

const START: &str = "a `#[service]` needs `async fn start(config: &<Config>, ctx: &mut \
                     Ctx<Self>) -> Result<Self, <Error>>`, or a plain `fn` for one that awaits \
                     nothing";

const WORK_FOR: &str =
    "a `#[service]` needs `fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self>`";

/// One global of the service: its view, and what it declares besides the view's properties.
#[derive(Default)]
struct Global {
    view: Option<Type>,
    /// The failure reason of the global's attempts.
    failure: Option<Type>,
    functions: Vec<Path>,
    queries: Vec<Path>,
    activities: Vec<Path>,
    events: Vec<Path>,
}

impl Global {
    /// Takes `meta` when its key is one of a global's, and says whether it is.
    fn take(&mut self, meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<bool> {
        let list = |meta: &syn::meta::ParseNestedMeta<'_>| -> syn::Result<Vec<Path>> {
            let mut paths = Vec::new();
            meta.parse_nested_meta(|inner| {
                paths.push(inner.path);
                Ok(())
            })?;
            Ok(paths)
        };
        if meta.path.is_ident("view") {
            self.view = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("failure") {
            self.failure = Some(meta.value()?.parse()?);
        } else if meta.path.is_ident("functions") {
            self.functions = list(meta)?;
        } else if meta.path.is_ident("queries") {
            self.queries = list(meta)?;
        } else if meta.path.is_ident("activities") {
            self.activities = list(meta)?;
        } else if meta.path.is_ident("events") {
            self.events = list(meta)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn is_empty(&self) -> bool {
        self.view.is_none()
            && self.failure.is_none()
            && self.functions.is_empty()
            && self.queries.is_empty()
            && self.activities.is_empty()
            && self.events.is_empty()
    }

    /// The view's name as written, which `#[action(global = …)]` repeats.
    fn view_name(&self) -> String {
        self.view
            .as_ref()
            .map(|view| view.to_token_stream().to_string())
            .unwrap_or_default()
    }
}

/// What `#[service(…)]` says.
#[derive(Default)]
struct Arguments {
    state: Option<Type>,
    lane: Option<Type>,
    name: Option<LitStr>,
    queue: Option<Expr>,
    /// How long a setter waits for an unavailable service.
    wait: Option<LitStr>,
    /// A service of one global says it at the top level.
    single: Global,
    /// A service of several says each in a `global(…)`.
    globals: Vec<Global>,
}

impl Arguments {
    fn parse(tokens: TokenStream) -> syn::Result<Self> {
        let mut arguments = Self::default();
        let parser = syn::meta::parser(|meta| {
            if meta.path.is_ident("state") {
                arguments.state = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("lane") {
                arguments.lane = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("name") {
                arguments.name = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("queue") {
                arguments.queue = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("wait") {
                arguments.wait = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("global") {
                let mut global = Global::default();
                meta.parse_nested_meta(|inner| {
                    if global.take(&inner)? {
                        Ok(())
                    } else {
                        Err(inner.error(
                            "unknown `global` attribute: it takes `view`, `failure`, \
                             `functions(…)`, `queries(…)`, `activities(…)` and `events(…)`",
                        ))
                    }
                })?;
                arguments.globals.push(global);
            } else if !arguments.single.take(&meta)? {
                return Err(meta.error(
                    "unknown `service` attribute: it takes `state`, `view`, `failure`, \
                     `functions(…)`, `queries(…)`, `activities(…)`, `events(…)`, `global(…)`, `lane`, `name`, \
                     `queue` and `wait`",
                ));
            }
            Ok(())
        });
        syn::parse::Parser::parse2(parser, tokens)?;
        Ok(arguments)
    }

    /// The globals, the first being the one an `#[action]` without `global` adds to.
    fn globals(&mut self, span: proc_macro2::Span) -> syn::Result<Vec<Global>> {
        let globals = if self.globals.is_empty() {
            vec![std::mem::take(&mut self.single)]
        } else if self.single.is_empty() {
            std::mem::take(&mut self.globals)
        } else {
            return Err(syn::Error::new(
                span,
                "a service with `global(…)` declares each global so: move the top-level `view`, \
                 `functions`, `queries`, `activities` and `events` into a `global(…)`",
            ));
        };
        let mut names = Vec::new();
        for global in &globals {
            let view = global.view.as_ref().ok_or_else(|| {
                syn::Error::new(
                    span,
                    "`#[service(state = <State>, view = <View>)]`, or a `global(view = <View>, …)` \
                     each: the view is missing",
                )
            })?;
            let name = global.view_name();
            if names.contains(&name) {
                return Err(syn::Error::new_spanned(view, "a view is one global"));
            }
            names.push(name);
        }
        Ok(globals)
    }
}

/// The global whose callback an `#[action]` is.
enum Callback {
    /// The first global.
    Default,
    /// The global of this view.
    Of(Box<Type>),
    /// None: an action the runtime, IPC or another service sends, which a config can't call.
    Internal,
}

/// An `#[action]` method, checked.
struct Handler {
    method: syn::Ident,
    action: Type,
    has_ctx: bool,
    is_async: bool,
    callback: Callback,
}

pub(crate) fn expand(attribute: TokenStream, item: ItemImpl) -> syn::Result<TokenStream> {
    let mut arguments = Arguments::parse(attribute)?;
    if let Some((_, path, _)) = &item.trait_ {
        return Err(syn::Error::new_spanned(
            path,
            "`#[service]` goes on the actor's own impl block (`impl Network { … }`), which it \
             makes into the `Actor` impl",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "a `#[service]` takes no generics",
        ));
    }
    let self_ty = &item.self_ty;
    let span = self_ty.span();
    let state = arguments.state.clone().ok_or_else(|| {
        syn::Error::new(
            span,
            "`#[service(state = <State>, view = <View>)]`: the state is missing",
        )
    })?;
    let globals = arguments.globals(span)?;

    let Members {
        start,
        work_for,
        wait_for_backend,
        kept,
        handlers,
    } = Members::sort(item.items)?;
    let start = start.ok_or_else(|| syn::Error::new(span, START))?;
    let work_for = work_for.ok_or_else(|| syn::Error::new(span, WORK_FOR))?;
    let (config, error) = check_start(&start)?;
    let start = wrap_start(start, &config, &error);

    let name = arguments
        .name
        .as_ref()
        .map_or_else(|| default_name(self_ty), LitStr::value);
    let queue = arguments
        .queue
        .as_ref()
        .map(|queue| quote! { const QUEUE: usize = #queue; });
    let wait = arguments
        .wait
        .as_ref()
        .map(|wait| {
            let milliseconds = attrs::milliseconds(&wait.value(), wait.span())?;
            Ok::<_, syn::Error>(quote! {
                const WAIT: ::std::time::Duration = ::std::time::Duration::from_millis(#milliseconds);
            })
        })
        .transpose()?;
    let lane = arguments
        .lane
        .as_ref()
        .map_or_else(|| quote! { () }, ToTokens::to_token_stream);
    let handlers_fn = handlers_fn(&handlers, &globals);
    let definitions = definitions(&globals, &handlers, &state)?;
    let internal = handlers
        .iter()
        .filter(|handler| matches!(handler.callback, Callback::Internal))
        .map(|handler| {
            let action = &handler.action;
            quote_spanned! {action.span()=> .internal::<#action>() }
        });
    let attempt_checks = attempt_checks(&globals, &handlers, self_ty);
    let attributes = &item.attrs;
    Ok(quote! {
        #attempt_checks

        #(#attributes)*
        impl #self_ty {
            #(#kept)*
        }

        impl ::atria_core::actor::Actor for #self_ty {
            const NAME: &'static str = #name;
            #queue
            #wait
            type Config = #config;
            type State = #state;
            type Wants = ::atria_core::definition::Wants;
            type Query = ::atria_core::definition::AnyQuery;
            type Answer = ::atria_core::definition::Answer;
            type Lane = #lane;
            type Error = #error;

            #handlers_fn

            #start

            #work_for

            #wait_for_backend
        }

        impl ::atria_core::definition::Service for #self_ty {
            fn definition() -> ::atria_core::definition::Definition {
                ::atria_core::definition::Definition::new(
                    <Self as ::atria_core::actor::Actor>::NAME,
                )
                .waiting(<Self as ::atria_core::actor::Actor>::WAIT)
                #(.global(#definitions))*
                #(#internal)*
            }
        }
    })
}

/// The actor's `handlers` function, which registers each action handler, when it has any.
fn handlers_fn(handlers: &[Handler], globals: &[Global]) -> Option<TokenStream> {
    let registrations = handlers
        .iter()
        .map(|handler| registration(handler, &quote! { Self }, failure_of(globals, handler)));
    (!handlers.is_empty()).then(|| {
        quote! {
            fn handlers(handlers: &mut ::atria_core::actor::Handlers<Self>) {
                #(#registrations)*
            }
        }
    })
}

/// The members of the block, sorted.
struct Members {
    start: Option<ImplItemFn>,
    work_for: Option<ImplItemFn>,
    wait_for_backend: Option<ImplItemFn>,
    /// What stays in the inherent impl, the handlers with their `#[action]` taken off.
    kept: Vec<ImplItem>,
    handlers: Vec<Handler>,
}

impl Members {
    fn sort(items: Vec<ImplItem>) -> syn::Result<Self> {
        let mut members = Self {
            start: None,
            work_for: None,
            wait_for_backend: None,
            kept: Vec::new(),
            handlers: Vec::new(),
        };
        for member in items {
            let ImplItem::Fn(mut function) = member else {
                members.kept.push(member);
                continue;
            };
            match function.sig.ident.to_string().as_str() {
                "start" => members.start = Some(function),
                "work_for" => members.work_for = Some(function),
                "wait_for_backend" => members.wait_for_backend = Some(function),
                _ => {
                    if let Some(callback) = take_action_attribute(&mut function)? {
                        members.add(check_action(&function, callback)?)?;
                    }
                    members.kept.push(ImplItem::Fn(function));
                }
            }
        }
        Ok(members)
    }

    fn add(&mut self, handler: Handler) -> syn::Result<()> {
        let key = handler.action.to_token_stream().to_string();
        if let Some(first) = self
            .handlers
            .iter()
            .find(|known| known.action.to_token_stream().to_string() == key)
        {
            return Err(syn::Error::new_spanned(
                &handler.action,
                format!(
                    "`{key}` has two `#[action]` handlers, `{}` and `{}`: an action type has one",
                    first.method, handler.method
                ),
            ));
        }
        self.handlers.push(handler);
        Ok(())
    }
}

/// The service's name when the attribute gives none: the type's in kebab case.
fn default_name(self_ty: &Type) -> String {
    let ident = match self_ty {
        Type::Path(path) => path.path.segments.last().map(|segment| &segment.ident),
        _ => None,
    };
    ident.map_or_else(String::new, attrs::kebab_ident)
}

/// The failure reason of the global whose callback `handler`'s action is, when it declares one.
fn failure_of<'a>(globals: &'a [Global], handler: &Handler) -> Option<&'a Type> {
    match &handler.callback {
        Callback::Default => globals.first(),
        Callback::Of(view) => {
            let name = view.to_token_stream().to_string();
            globals.iter().find(|global| global.view_name() == name)
        }
        Callback::Internal => None,
    }?
    .failure
    .as_ref()
}

/// A check that the handler of an action with an attempt reports it.
fn reported(handler: &Handler, self_ty: &Type) -> TokenStream {
    let action = &handler.action;
    let function = registration_handler(handler, &quote! { #self_ty });
    quote_spanned! {action.span()=>
        const _: () = assert!(
            (<#action as ::atria_core::definition::Callback>::ATTEMPT.is_none()
                && <#action as ::atria_core::definition::Callback>::FEEDS.is_none())
                || ::atria_core::definition::__private::reports::<#self_ty, #action, _, _>(
                    &#function
                ),
            "the handler of an action with an attempt reports it: it returns `Done<…>`"
        );
    }
}

/// A compile-time check that `ty`, an action or a query, has no attempt: `reason` says why not.
fn no_attempt(ty: &impl Spanned, none: &TokenStream, reason: &str) -> TokenStream {
    quote_spanned! {ty.span()=>
        const _: () = assert!(#none, #reason);
    }
}

/// The checks that an attempt has what it needs, as constants, so `cargo check` reports them: a
/// global without `failure` has no action or query with an attempt, an action no config calls has
/// none, and the handler of an action with an attempt reports it.
fn attempt_checks(globals: &[Global], handlers: &[Handler], self_ty: &Type) -> TokenStream {
    let mut checks = TokenStream::new();
    for (index, global) in globals.iter().enumerate() {
        let name = global.view_name();
        if global.failure.is_some() {
            for handler in handlers {
                let ours = match &handler.callback {
                    Callback::Default => index == 0,
                    Callback::Of(view) => view.to_token_stream().to_string() == name,
                    Callback::Internal => false,
                };
                if ours {
                    checks.extend(reported(handler, self_ty));
                }
            }
            continue;
        }
        let reason = format!(
            "`{name}` has an attempt but its `#[service]` has no `failure`: add \
             `failure = <Global>FailureReason`, the reason type of its attempts"
        );
        for handler in handlers {
            let ours = match &handler.callback {
                Callback::Default => index == 0,
                Callback::Of(view) => view.to_token_stream().to_string() == name,
                Callback::Internal => false,
            };
            if ours {
                let action = &handler.action;
                let none = quote! {
                    <#action as ::atria_core::definition::Callback>::ATTEMPT.is_none()
                        && <#action as ::atria_core::definition::Callback>::FEEDS.is_none()
                };
                checks.extend(no_attempt(action, &none, &reason));
            }
        }
        for query in global.queries.iter().chain(&global.functions) {
            let none = quote! { <#query as ::atria_core::definition::Query>::ATTEMPT.is_none() };
            checks.extend(no_attempt(query, &none, &reason));
        }
    }
    for handler in handlers {
        if matches!(handler.callback, Callback::Internal) {
            let action = &handler.action;
            let none = quote! {
                <#action as ::atria_core::definition::Callback>::ATTEMPT.is_none()
                    && <#action as ::atria_core::definition::Callback>::FEEDS.is_none()
            };
            checks.extend(no_attempt(
                action,
                &none,
                "an internal action has no callback, so no attempt",
            ));
        }
    }
    checks
}

/// Each global's definition: the view's, with its actions, queries, activities and events.
fn definitions(
    globals: &[Global],
    handlers: &[Handler],
    state: &Type,
) -> syn::Result<Vec<TokenStream>> {
    let names: Vec<String> = globals.iter().map(Global::view_name).collect();
    for handler in handlers {
        if let Callback::Of(view) = &handler.callback {
            let name = view.to_token_stream().to_string();
            if !names.contains(&name) {
                return Err(syn::Error::new_spanned(
                    view,
                    format!(
                        "`{name}` isn't a view of this service, which declares `{}`",
                        names.join("`, `")
                    ),
                ));
            }
        }
    }
    let definitions = globals.iter().enumerate().map(|(index, global)| {
        let name = global.view_name();
        let actions = handlers
            .iter()
            .filter(|handler| match &handler.callback {
                Callback::Default => index == 0,
                Callback::Of(view) => view.to_token_stream().to_string() == name,
                Callback::Internal => false,
            })
            .map(|handler| {
                let action = &handler.action;
                quote_spanned! {action.span()=> .action::<#action>() }
            });
        let functions = global.functions.iter().map(|function| {
            global.failure.as_ref().map_or_else(
                || quote_spanned! {function.span()=> .function::<#function, #state, _>() },
                |failure| {
                    quote_spanned! {function.span()=>
                        .function_failing::<#function, #state, _, #failure>()
                    }
                },
            )
        });
        let queries = global
            .queries
            .iter()
            .map(|query| quote_spanned! {query.span()=> .query::<#query>() });
        let activities = global
            .activities
            .iter()
            .map(|activity| quote_spanned! {activity.span()=> .activity::<#activity>() });
        let events = global
            .events
            .iter()
            .map(|event| quote_spanned! {event.span()=> .event::<#event>() });
        let new = global.view.as_ref().map(|view| {
            quote_spanned! {view.span()=>
                ::atria_core::definition::GlobalDef::new::<#view, #state>()
            }
        });
        let attempts = global
            .failure
            .as_ref()
            .zip(global.view.as_ref())
            .map(|(failure, view)| {
                quote_spanned! {failure.span()=>
                    .attempts::<#view, #failure>()
                }
            });
        quote! { #new #(#actions)* #(#functions)* #(#queries)* #(#activities)* #(#events)* #attempts }
    });
    Ok(definitions.collect())
}

/// Removes `#[action]` from `function`: `None` when it wasn't there, else whose callback it is.
fn take_action_attribute(function: &mut ImplItemFn) -> syn::Result<Option<Callback>> {
    const USAGE: &str = "`#[action]` takes `global = <View>` (a callback of that global, not \
                         the first) or `internal` (no callback): how an action queues and \
                         what it does is said on its type (`#[action(command, repeat)]` or \
                         `#[action(setter, target = id)]` with `#[derive(Action)]`)";
    let mut found = None;
    let mut error = None;
    function.attrs.retain(|attr| {
        if !attr.path().is_ident("action") {
            return true;
        }
        let parsed = match &attr.meta {
            Meta::Path(_) => Ok(Callback::Default),
            Meta::List(_) => {
                let mut callback = Callback::Default;
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("internal") {
                        callback = Callback::Internal;
                        Ok(())
                    } else if meta.path.is_ident("global") {
                        callback = Callback::Of(Box::new(meta.value()?.parse()?));
                        Ok(())
                    } else {
                        Err(meta.error(USAGE))
                    }
                })
                .map(|()| callback)
            }
            Meta::NameValue(_) => Err(syn::Error::new_spanned(attr, USAGE)),
        };
        match parsed {
            Ok(callback) => found = Some(callback),
            Err(refused) => error = Some(refused),
        }
        false
    });
    match error {
        Some(error) => Err(error),
        None => Ok(found),
    }
}

/// The handler `function` is, or why its signature isn't one.
fn check_action(function: &ImplItemFn, callback: Callback) -> syn::Result<Handler> {
    let signature = &function.sig;
    if !signature.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &signature.generics,
            "an `#[action]` takes no generics",
        ));
    }
    let mut inputs = signature.inputs.iter();
    match inputs.next() {
        Some(FnArg::Receiver(receiver))
            if receiver.reference.is_some() && receiver.mutability.is_some() => {}
        Some(other) => return Err(syn::Error::new_spanned(other, SIGNATURE)),
        None => return Err(syn::Error::new_spanned(signature, SIGNATURE)),
    }
    let action = match inputs.next() {
        Some(FnArg::Typed(typed)) => match &*typed.ty {
            Type::Reference(reference) => {
                let by_value = reference.elem.to_token_stream();
                return Err(syn::Error::new_spanned(
                    &typed.ty,
                    format!("an `#[action]` takes its action by value: `_: {by_value}`"),
                ));
            }
            ty => ty.clone(),
        },
        _ => return Err(syn::Error::new_spanned(signature, SIGNATURE)),
    };
    let has_ctx = match inputs.next() {
        None => false,
        Some(FnArg::Typed(typed)) if is_ctx(&typed.ty) => true,
        Some(other) => return Err(syn::Error::new_spanned(other, SIGNATURE)),
    };
    if let Some(extra) = inputs.next() {
        return Err(syn::Error::new_spanned(extra, SIGNATURE));
    }
    if let ReturnType::Type(_, ty) = &signature.output
        && !returns_outcome(ty)
    {
        return Err(syn::Error::new_spanned(
            ty,
            "an `#[action]` returns nothing, `Result<(), <Error>>` or `Done<<Reason>>`",
        ));
    }
    Ok(Handler {
        method: signature.ident.clone(),
        action,
        has_ctx,
        is_async: signature.asyncness.is_some(),
        callback,
    })
}

/// Whether `ty` is `&mut Ctx<…>`.
fn is_ctx(ty: &Type) -> bool {
    let Type::Reference(reference) = ty else {
        return false;
    };
    let Type::Path(path) = &*reference.elem else {
        return false;
    };
    reference.mutability.is_some()
        && path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Ctx")
}

/// Whether `ty` is `()` or a `Result`.
fn returns_outcome(ty: &Type) -> bool {
    match ty {
        Type::Tuple(tuple) => tuple.elems.is_empty(),
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Result" || segment.ident == "Done"),
        _ => false,
    }
}

/// The handler as the table takes it, through an adapter when it takes no context. `me` is the
/// actor's type.
fn registration_handler(handler: &Handler, me: &TokenStream) -> TokenStream {
    let Handler {
        method,
        action,
        has_ctx,
        is_async,
        ..
    } = handler;
    match (has_ctx, is_async) {
        (true, _) => quote! { #me::#method },
        (false, true) => quote! {
            async |actor: &mut #me,
                   action: #action,
                   _ctx: &mut ::atria_core::actor::Ctx<#me>| {
                #me::#method(actor, action).await
            }
        },
        (false, false) => quote! {
            |actor: &mut #me, action: #action, _ctx: &mut ::atria_core::actor::Ctx<#me>| {
                #me::#method(actor, action)
            }
        },
    }
}

/// The handler's registration in the actor's table. An action of a global with a `failure` is
/// registered with it, which the handler's reason is checked against.
fn registration(handler: &Handler, me: &TokenStream, failure: Option<&Type>) -> TokenStream {
    let action = &handler.action;
    let register = failure.map_or_else(
        || quote_spanned! {action.span()=> action::<#action, _, _> },
        |failure| quote_spanned! {action.span()=> reporting::<#action, #failure, _, _> },
    );
    let handler = registration_handler(handler, me);
    quote! { handlers.#register(#handler); }
}

/// The config and error types `start`'s signature names, or why it isn't the one a service has.
fn check_start(start: &ImplItemFn) -> syn::Result<(Type, Type)> {
    let signature = &start.sig;
    let mut inputs = signature.inputs.iter();
    let config = match inputs.next() {
        Some(FnArg::Typed(typed)) => match &*typed.ty {
            Type::Reference(reference) if reference.mutability.is_none() => {
                (*reference.elem).clone()
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    &typed.ty,
                    "`start` takes its config by reference: `config: &<Config>`",
                ));
            }
        },
        Some(FnArg::Receiver(receiver)) => {
            return Err(syn::Error::new_spanned(
                receiver,
                "`start` makes the actor, so it takes no `self`",
            ));
        }
        None => return Err(syn::Error::new_spanned(signature, START)),
    };
    if !matches!(inputs.next(), Some(FnArg::Typed(typed)) if is_ctx(&typed.ty)) {
        return Err(syn::Error::new_spanned(&signature.inputs, START));
    }
    let error = start_error(signature).ok_or_else(|| {
        let at = match &signature.output {
            ReturnType::Type(_, ty) => ty.span(),
            ReturnType::Default => signature.ident.span(),
        };
        syn::Error::new(
            at,
            "`start` returns `Result<Self, <Error>>`: its error type is the service's",
        )
    })?;
    for named in [&config, &error] {
        if names_self(named) {
            return Err(syn::Error::new_spanned(
                named,
                "`start`'s signature names the actor's types, so it names them itself: \
                 `config: &Backends`, `Result<Self, Error>`, not `Self::Config` or `Self::Error`",
            ));
        }
    }
    Ok((config, error))
}

/// `start` as the `Actor` impl takes it: a plain `fn start` runs inside the future, when the
/// start is polled, so the runtime times it and catches its panic as the start's.
fn wrap_start(start: ImplItemFn, config: &Type, error: &Type) -> ImplItemFn {
    let signature = &start.sig;
    let returns_future = match &signature.output {
        ReturnType::Type(_, ty) => future_output(ty).is_some(),
        ReturnType::Default => false,
    };
    if signature.asyncness.is_some() || returns_future {
        return start;
    }
    let ImplItemFn {
        attrs, sig, block, ..
    } = start;
    let parameters = sig.inputs.iter();
    syn::parse_quote! {
        #(#attrs)*
        fn start(
            config: &#config,
            ctx: &mut ::atria_core::actor::Ctx<Self>,
        ) -> impl ::std::future::Future<Output = ::std::result::Result<Self, #error>> {
            async move {
                let start = |#(#parameters),*| -> ::std::result::Result<Self, #error> #block;
                start(config, ctx)
            }
        }
    }
}

/// Whether `ty` is a path through `Self`, which the `Actor` impl would define by itself.
fn names_self(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => {
            path.qself.is_some()
                || path
                    .path
                    .segments
                    .first()
                    .is_some_and(|segment| segment.ident == "Self")
        }
        _ => false,
    }
}

/// The `E` of `start`'s `Result<Self, E>`, in an `async fn`, an `impl Future` or a plain `fn`.
fn start_error(signature: &syn::Signature) -> Option<Type> {
    let ReturnType::Type(_, ty) = &signature.output else {
        return None;
    };
    let result = if signature.asyncness.is_some() {
        &**ty
    } else {
        future_output(ty).unwrap_or(ty)
    };
    let Type::Path(path) = result else {
        return None;
    };
    let segment = path.path.segments.last()?;
    if segment.ident != "Result" {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match arguments.args.iter().nth(1) {
        Some(GenericArgument::Type(error)) => Some(error.clone()),
        _ => None,
    }
}

/// The `T` of `impl Future<Output = T>`.
fn future_output(ty: &Type) -> Option<&Type> {
    let Type::ImplTrait(bounds) = ty else {
        return None;
    };
    bounds.bounds.iter().find_map(|bound| {
        let TypeParamBound::Trait(bound) = bound else {
            return None;
        };
        let segment = bound.path.segments.last()?;
        let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
            return None;
        };
        arguments.args.iter().find_map(|argument| match argument {
            GenericArgument::AssocType(output) if output.ident == "Output" => Some(&output.ty),
            _ => None,
        })
    })
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn message(attribute: TokenStream, item: ItemImpl) -> String {
        expand(attribute, item)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn start_names_the_config_and_error_types_itself() {
        let item: ItemImpl = parse_quote! {
            impl Probe {
                async fn start(config: &Self::Config, ctx: &mut Ctx<Self>) -> Result<Self, E> {
                    Ok(Self)
                }
                fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
                    Work::new()
                }
            }
        };
        let text = message(quote! { state = (), view = ProbeView }, item);
        assert!(text.contains("not `Self::Config`"), "{text}");
    }

    #[test]
    fn a_start_that_returns_an_impl_future_names_its_error() {
        let item: ItemImpl = parse_quote! {
            impl Probe {
                fn start(
                    config: &Backends,
                    ctx: &mut Ctx<Self>,
                ) -> impl Future<Output = Result<Self, Failure>> {
                    async { Ok(Self) }
                }
                fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
                    Work::new()
                }
            }
        };
        let expanded = expand(quote! { state = (), view = ProbeView }, item)
            .map(|tokens| tokens.to_string())
            .unwrap_or_default();
        assert!(expanded.contains("type Error = Failure"), "{expanded}");
        assert!(expanded.contains("type Config = Backends"), "{expanded}");
    }

    #[test]
    fn a_plain_start_runs_when_the_start_is_polled() {
        let item: ItemImpl = parse_quote! {
            impl Probe {
                fn start((): &(), ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
                    Ok(Self)
                }
                fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
                    Work::new()
                }
            }
        };
        let expanded = expand(quote! { state = (), view = ProbeView }, item)
            .map(|tokens| tokens.to_string())
            .unwrap_or_default();
        assert!(expanded.contains("type Error = Infallible"), "{expanded}");
        assert!(
            expanded.contains("async move { let start = | () : & ()"),
            "{expanded}"
        );
        assert!(expanded.contains("start (config , ctx) }"), "{expanded}");
    }

    #[test]
    fn a_trait_impl_and_a_missing_view_are_refused() {
        let item: ItemImpl = parse_quote! { impl Actor for Probe {} };
        let text = message(quote! { state = (), view = ProbeView }, item);
        assert!(text.contains("the actor's own impl block"), "{text}");
        let item: ItemImpl = parse_quote! { impl Probe {} };
        assert!(message(quote! { state = () }, item).contains("the view is missing"));
        let item: ItemImpl = parse_quote! { impl Probe {} };
        let text = message(quote! { state = (), view = A, global(view = B) }, item);
        assert!(text.contains("declares each global so"), "{text}");
        let item: ItemImpl = parse_quote! { impl Probe {} };
        let text = message(
            quote! { state = (), global(view = A), global(view = A) },
            item,
        );
        assert!(text.contains("a view is one global"), "{text}");
        let item: ItemImpl = parse_quote! { impl Probe {} };
        let text = message(quote! { state = (), view = V, colour = red }, item);
        assert!(text.contains("unknown `service` attribute"), "{text}");
    }
}
