//! `#[derive(Action)]`.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::parse::Parse as _;
use syn::spanned::Spanned;
use syn::{DeriveInput, Ident};

use crate::attrs;
use crate::fields::{self, Field};

const ACTION: &str = "action";

/// The fields that name an action's target.
enum Target {
    /// Not said.
    Unsaid,
    /// `target = none`: one attempt for the whole action.
    None,
    /// `target = field` or `target = (a, b)`.
    Fields(Vec<Ident>),
}

/// What an action does: it sets a value, or does something once.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Unsaid,
    Setter,
    Command,
}

/// What `#[action(…)]` on the struct says.
#[expect(
    clippy::struct_excessive_bools,
    reason = "a flag each of the attribute's words"
)]
struct Options {
    kind: Kind,
    repeat: bool,
    no_wait: bool,
    activates: bool,
    window_point: bool,
    attempt: bool,
    /// `reports = Other`: the action whose attempt this one reports through.
    feeds: Option<syn::Path>,
    target: Target,
    /// Where `target` was written, for the errors about it.
    target_at: Option<Span>,
}

fn target(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<Target> {
    let input = meta.value()?;
    if input.peek(syn::token::Paren) {
        let content;
        syn::parenthesized!(content in input);
        let fields = content.parse_terminated(Ident::parse, syn::Token![,])?;
        return Ok(Target::Fields(fields.into_iter().collect()));
    }
    let ident: Ident = input.parse()?;
    Ok(if ident == "none" {
        Target::None
    } else {
        Target::Fields(vec![ident])
    })
}

/// Sets the action's `kind`, which it says once.
fn set_kind(meta: &syn::meta::ParseNestedMeta<'_>, kind: &mut Kind, to: Kind) -> syn::Result<()> {
    if *kind != Kind::Unsaid {
        return Err(meta.error("an action is a `setter` or a `command`, not both"));
    }
    *kind = to;
    Ok(())
}

fn options(input: &DeriveInput) -> syn::Result<Options> {
    let mut options = Options {
        kind: Kind::Unsaid,
        repeat: false,
        no_wait: false,
        activates: false,
        window_point: false,
        attempt: false,
        feeds: None,
        target: Target::Unsaid,
        target_at: None,
    };
    attrs::parse(&input.attrs, ACTION, |meta| {
        let path = &meta.path;
        if path.is_ident("setter") {
            set_kind(meta, &mut options.kind, Kind::Setter)?;
        } else if path.is_ident("command") {
            set_kind(meta, &mut options.kind, Kind::Command)?;
        } else if path.is_ident("repeat") {
            if options.kind == Kind::Setter {
                return Err(
                    meta.error("`repeat` is for a `command`: a setter's newer value replaces")
                );
            }
            options.repeat = true;
        } else if path.is_ident("no_wait") {
            options.no_wait = true;
        } else if path.is_ident("activates") {
            options.activates = true;
        } else if path.is_ident("window_point") {
            options.window_point = true;
        } else if path.is_ident("attempt") {
            if meta.input.peek(syn::Token![=]) {
                return Err(meta.error(
                    "`attempt` takes no value: to report through another action's attempt, write \
                     `reports = <Action>`",
                ));
            }
            options.attempt = true;
        } else if path.is_ident("reports") {
            options.feeds = Some(meta.value()?.parse()?);
        } else if path.is_ident("target") {
            options.target_at = Some(path.span());
            options.target = target(meta)?;
        } else {
            return Err(meta.error(
                "unknown `action` attribute: an action takes `setter`, `command`, `repeat`, \
                 `no_wait`, `activates`, `window_point`, `attempt`, `reports = <Action>` and \
                 `target = <field>`",
            ));
        }
        Ok(())
    })?;
    Ok(options)
}

/// The positions among `passed` of the target fields, and the checks that each is one of them.
fn target_positions(
    ident: &Ident,
    passed: &[Field<'_>],
    target: &Target,
) -> syn::Result<Vec<usize>> {
    let fields = match target {
        Target::Unsaid => {
            return Err(syn::Error::new_spanned(
                ident,
                "an action with an attempt says what it acts on: `target = <field>`, \
                 `target = (<fields>)` or `target = none`",
            ));
        }
        Target::None => return Ok(Vec::new()),
        Target::Fields(fields) => fields,
    };
    fields
        .iter()
        .map(|field| {
            passed
                .iter()
                .position(|known| known.ident == field)
                .ok_or_else(|| {
                    syn::Error::new_spanned(field, format!("`{field}` is no field of the action"))
                })
        })
        .collect()
}

/// The fields a call passes, and the initializer of the token field.
fn fields_of(input: &DeriveInput, activates: bool) -> syn::Result<(Vec<Field<'_>>, TokenStream)> {
    let mut token = None;
    let mut passed = Vec::new();
    for field in attrs::struct_fields(input, "Action")? {
        let mut is_token = false;
        attrs::parse(&field.attrs, ACTION, |meta| {
            if meta.path.is_ident("token") {
                is_token = true;
                Ok(())
            } else {
                Err(meta.error("unknown `action` attribute: a field takes `token`"))
            }
        })?;
        if is_token {
            if token.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "an action has one `#[action(token)]` field",
                ));
            }
            token = Some(field);
        } else {
            passed.extend(Field::new(field));
        }
    }
    let token_init = match (activates, token) {
        (true, Some(field)) => {
            // at the call site: on the field's own span, clippy asks a field named `token` for
            // the shorthand
            let member = field.ident.as_ref().map(|member| format_ident!("{member}"));
            quote! { #member: token, }
        }
        (false, None) => TokenStream::new(),
        (true, None) => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "an `#[action(activates)]` takes its token in a field marked `#[action(token)]`: \
                 `token: Option<String>`",
            ));
        }
        (false, Some(field)) => {
            return Err(syn::Error::new_spanned(
                field,
                "an `#[action(token)]` field is for an `#[action(activates)]` action",
            ));
        }
    };
    Ok((passed, token_init))
}

/// Whether `ty` is or holds a `Secret` (`Secret`, `Vec<Secret>`, `Option<Secret>`), by name.
fn names_secret(ty: &syn::Type) -> bool {
    let syn::Type::Path(path) = ty else {
        return false;
    };
    path.path.segments.iter().any(|segment| {
        segment.ident == "Secret"
            || matches!(&segment.arguments, syn::PathArguments::AngleBracketed(arguments)
                if arguments.args.iter().any(|argument| matches!(argument,
                    syn::GenericArgument::Type(inner) if names_secret(inner))))
    })
}

/// `window_point` needs the fields `x: Length` and `y: Length`.
fn check_point(ident: &Ident, passed: &[Field<'_>]) -> syn::Result<()> {
    let is_length = |name: &str| {
        passed.iter().any(|field| {
            field.ident == name
                && matches!(field.ty, syn::Type::Path(path)
                    if path.path.segments.last().is_some_and(|last| last.ident == "Length"))
        })
    };
    if is_length("x") && is_length("y") {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            ident,
            "`window_point` takes the fields `x: Length` and `y: Length`",
        ))
    }
}

/// What the options say beyond the attempt, checked against the fields.
fn check(ident: &Ident, options: &Options, passed: &[Field<'_>]) -> syn::Result<()> {
    let Options {
        kind,
        repeat,
        no_wait,
        target,
        target_at,
        ..
    } = options;
    let attempt = &(options.attempt || options.feeds.is_some());
    if options.window_point {
        check_point(ident, passed)?;
    }
    if options.feeds.is_some() {
        if options.attempt {
            return Err(syn::Error::new_spanned(
                ident,
                "an action has an attempt of its own (`attempt`) or reports through another's \
                 (`reports = <Action>`), not both",
            ));
        }
        if *kind != Kind::Command {
            return Err(syn::Error::new_spanned(
                ident,
                "`reports` is for a `command`",
            ));
        }
        if let Some(at) = target_at {
            return Err(syn::Error::new(
                *at,
                "an action that `reports = …` takes its target from that action's, by field \
                 name: it has no `target` of its own",
            ));
        }
    }
    match kind {
        Kind::Unsaid => {
            return Err(syn::Error::new_spanned(
                ident,
                "an action says what it does: `#[action(setter, …)]` or `#[action(command)]`",
            ));
        }
        Kind::Setter => {
            if matches!(target, Target::Unsaid) {
                return Err(syn::Error::new_spanned(
                    ident,
                    "a setter says what it sets: `target = <field>`, `target = (<fields>)` or \
                     `target = none`",
                ));
            }
        }
        Kind::Command => {
            if options.attempt && matches!(target, Target::Unsaid) {
                return Err(syn::Error::new_spanned(
                    ident,
                    "an action with an attempt says what it acts on: `target = <field>`, \
                     `target = (<fields>)` or `target = none`",
                ));
            }
            if !*attempt && let Some(at) = target_at {
                return Err(syn::Error::new(
                    *at,
                    "only a setter or an action with an attempt has a target",
                ));
            }
        }
    }
    if *repeat && *kind != Kind::Command {
        return Err(syn::Error::new_spanned(
            ident,
            "`repeat` is for a `command`",
        ));
    }
    if *no_wait && *kind != Kind::Command {
        return Err(syn::Error::new_spanned(
            ident,
            "`no_wait` is for a `command`",
        ));
    }
    // a call made while the service is unavailable waits in its queue, which a secret never does
    if !*no_wait && let Some(field) = passed.iter().find(|field| names_secret(field.ty)) {
        return Err(syn::Error::new_spanned(
            field.ty,
            "an action that carries a `Secret` never waits for a service: \
             `#[action(command, no_wait, …)]`",
        ));
    }
    if *kind == Kind::Setter {
        let named = match target {
            Target::Fields(fields) => fields.len(),
            _ => 0,
        };
        if passed.len() <= named {
            return Err(syn::Error::new_spanned(
                ident,
                "a setter has a value to set",
            ));
        }
    }
    Ok(())
}

/// The declaration of an action that reports through `fed`'s attempt: its target is the fields
/// named as `fed`'s target is, found among this action's own.
fn feed_tokens(fed: &syn::Path, passed: &[Field<'_>]) -> TokenStream {
    let own = passed.iter().map(|field| field.ident.to_string());
    let target = quote_spanned! {fed.span()=>
        ::atria_core::definition::__private::feed_target::<
            { <#fed as ::atria_core::definition::Callback>::TARGET_NAMES.len() },
        >(<#fed as ::atria_core::definition::Callback>::TARGET_NAMES, &[#(#own),*])
    };
    quote! {
        const TARGET: &'static [usize] = &#target;
        const FEEDS: ::std::option::Option<::atria_core::definition::FeedDecl> =
            ::std::option::Option::Some(::atria_core::definition::FeedDecl {
                action: <#fed as ::atria_core::definition::Callback>::NAME,
                target: &#target,
            });
    }
}

/// The `ATTEMPT` constant of the callback, and the checks that its target fields can name one.
fn attempt_tokens(
    ident: &Ident,
    options: &Options,
    passed: &[Field<'_>],
) -> syn::Result<(TokenStream, TokenStream)> {
    let reports = options.attempt || options.feeds.is_some();
    let has_target = options.kind == Kind::Setter || reports;
    if !has_target {
        return Ok((TokenStream::new(), TokenStream::new()));
    }
    if let Some(fed) = &options.feeds {
        return Ok((feed_tokens(fed, passed), TokenStream::new()));
    }
    let positions = target_positions(ident, passed, &options.target)?;
    let names: Vec<String> = match &options.target {
        Target::Fields(fields) => fields.iter().map(ToString::to_string).collect(),
        _ => Vec::new(),
    };
    let target = quote! {
        const TARGET: &'static [usize] = &[#(#positions),*];
        const TARGET_NAMES: &'static [&'static str] = &[#(#names),*];
    };
    if !reports {
        return Ok((target, TokenStream::new()));
    }
    let checks = positions
        .iter()
        .filter_map(|at| passed.get(*at))
        .map(|field| {
            let ty = field.ty;
            quote_spanned! {ty.span()=>
                ::atria_core::definition::__private::target::<#ty>();
            }
        });
    let callback = format!("{}-attempt", attrs::kebab_ident(ident));
    let declared = quote! {
        const ATTEMPT: ::std::option::Option<::atria_core::definition::AttemptDecl> =
            ::std::option::Option::Some(::atria_core::definition::AttemptDecl {
                callback: #callback,
                target: &[#(#positions),*],
            });
    };
    Ok((
        quote! {
            #target
            #declared
        },
        quote! {
            const _: () = {
                #[allow(dead_code)]
                fn targets_are_plain_values() {
                    #(#checks)*
                }
            };
        },
    ))
}

/// What the action's `ActionType` says: its kind, whether it waits for an unavailable service,
/// and which waiting action a newer one replaces.
fn action_type(options: &Options, target: &Target) -> TokenStream {
    let Options {
        kind,
        repeat,
        no_wait,
        ..
    } = options;
    let (kind_value, waits) = match kind {
        Kind::Setter => (quote! { ::atria_core::actor::ActionKind::Setter }, true),
        _ => (
            quote! { ::atria_core::actor::ActionKind::Command { repeat: #repeat } },
            !*no_wait,
        ),
    };
    let replaces = if *kind == Kind::Setter {
        let fields = match target {
            Target::Fields(fields) => fields.as_slice(),
            _ => &[],
        };
        let same = fields.iter().map(|field| {
            quote_spanned! {field.span()=> self.#field == waiting.#field }
        });
        let body = if fields.is_empty() {
            quote! { true }
        } else {
            quote! { #(#same)&&* }
        };
        let waiting = if fields.is_empty() {
            quote! { _waiting }
        } else {
            quote! { waiting }
        };
        quote! {
            fn replaces(&self, #waiting: &Self) -> bool {
                #body
            }
        }
    } else {
        TokenStream::new()
    };
    quote! {
        const KIND: ::atria_core::actor::ActionKind = #kind_value;
        const WAITS: bool = #waits;
        #replaces
    }
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let ident = &input.ident;
    let doc = attrs::required_doc(&input.attrs, ident)?;
    let options = options(input)?;
    let activates = options.activates;
    let window_point = options.window_point;
    let (passed, token_init) = fields_of(input, activates)?;
    check(ident, &options, &passed)?;
    let (declaration, target_checks) = attempt_tokens(ident, &options, &passed)?;
    let attempt = if options.attempt || options.feeds.is_some() {
        quote! { ::atria_core::actor::HasAttempt }
    } else {
        quote! { ::atria_core::actor::NoAttempt }
    };
    let action_type = action_type(&options, &options.target);
    let token_parameter = if activates {
        quote! { token }
    } else {
        quote! { _token }
    };
    let name = attrs::kebab_ident(ident);
    let declare = fields::declare(&passed);
    let parse = fields::parse(&name, &passed, &token_init);
    let values = fields::values(&passed);
    Ok(quote! {
        #target_checks

        #[automatically_derived]
        impl ::atria_core::actor::ActionType for #ident {
            #action_type
        }

        #[automatically_derived]
        impl ::atria_core::definition::Callback for #ident {
            type Attempt = #attempt;
            const NAME: &'static str = #name;
            const DOC: &'static str = #doc;
            const ACTIVATES: bool = #activates;
            const WINDOW_POINT: bool = #window_point;
            #declaration

            fn arguments(
                arguments: &mut ::std::vec::Vec<::atria_core::definition::Argument>,
                declarations: &mut ::atria_core::definition::Declarations,
            ) {
                #declare
            }

            fn parse(
                arguments: &[::atria_core::definition::Value],
                #token_parameter: ::std::option::Option<::std::string::String>,
            ) -> ::std::result::Result<Self, ::atria_core::definition::ArgumentError> {
                #parse
            }

            fn to_values(&self) -> ::std::vec::Vec<::atria_core::definition::Value> {
                #values
            }
        }
    })
}
