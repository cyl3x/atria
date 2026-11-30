//! `#[derive(View)]`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{DeriveInput, Ident, LitStr, Type};

use crate::attrs;
use crate::shape::has_of;

const VIEW: &str = "view";

/// How a counting window's reads of a field reach the service.
enum Read {
    /// Not at all.
    Not,
    /// Whether it is read.
    Watched,
    /// Read every so many milliseconds, or at a rate ask's interval.
    Rate(u64),
    /// A copy of another field: a read of it counts as a read of that one.
    From(Ident),
}

/// A field as the View derive reads it.
struct Field {
    ident: Ident,
    /// Its Slint name.
    name: String,
    /// The field's type, the `T` of an `Option<T>`.
    ty: Type,
    optional: bool,
    doc: String,
    has_doc: Option<String>,
    key: Option<Ident>,
    by_position: bool,
    long: bool,
    read: Read,
    /// The activity whose element fills it.
    activity: Option<Type>,
}

impl Field {
    fn parse(field: &syn::Field) -> syn::Result<Self> {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new_spanned(field, "fields must be named"))?;
        let doc = attrs::required_doc(&field.attrs, &ident)?;
        let mut name = attrs::kebab_field(&ident);
        let (mut has_doc, mut key) = (None, None);
        let (mut by_position, mut long) = (false, false);
        let mut read = Read::Not;
        let mut activity = None;
        attrs::parse(&field.attrs, VIEW, |meta| {
            if meta.path.is_ident("rename") {
                name = attrs::string(meta)?;
            } else if meta.path.is_ident("has_doc") {
                has_doc = Some(attrs::string(meta)?);
            } else if meta.path.is_ident("key") {
                key = Some(attrs::ident(meta)?);
            } else if meta.path.is_ident("by_position") {
                by_position = true;
            } else if meta.path.is_ident("long") {
                long = true;
            } else if meta.path.is_ident("activity") {
                activity = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("watched") {
                if !matches!(read, Read::Not) {
                    return Err(meta.error("a field takes `rate` or `watched`, not both"));
                }
                read = Read::Watched;
            } else if meta.path.is_ident("from") {
                if !matches!(read, Read::Not) {
                    return Err(
                        meta.error("a field takes `from`, `rate` or `watched`, one of them")
                    );
                }
                read = Read::From(attrs::ident(meta)?);
            } else if meta.path.is_ident("rate") {
                if !matches!(read, Read::Not) {
                    return Err(meta.error("a field takes `rate` or `watched`, not both"));
                }
                let text = meta.value()?.parse::<LitStr>()?;
                read = Read::Rate(attrs::milliseconds(&text.value(), text.span())?);
            } else {
                return Err(meta.error(
                    "unknown `view` attribute: a field takes `rename`, `has_doc`, `key`, \
                     `by_position`, `long`, `rate`, `watched`, `from` and `activity`",
                ));
            }
            Ok(())
        })?;
        let (ty, optional) = match attrs::option_inner(&field.ty) {
            Some(inner) => (inner.clone(), true),
            None => (field.ty.clone(), false),
        };
        if has_doc.is_some() && !optional {
            return Err(syn::Error::new_spanned(
                &ident,
                "`has_doc` is for an `Option` field",
            ));
        }
        if (key.is_some() || by_position) && (optional || attrs::vec_inner(&ty).is_none()) {
            return Err(syn::Error::new_spanned(
                &ident,
                "`key` and `by_position` are for a `Vec` field",
            ));
        }
        if key.is_some() && by_position {
            return Err(syn::Error::new_spanned(
                &ident,
                "a `Vec` field takes `key` or `by_position`, not both",
            ));
        }
        Ok(Self {
            ident,
            name,
            ty,
            optional,
            doc,
            has_doc,
            key,
            by_position,
            long,
            read,
            activity,
        })
    }
}

/// What the derive writes for a field.
#[derive(Default)]
struct Parts {
    pushes: TokenStream,
    diff: TokenStream,
    constant: TokenStream,
    check: TokenStream,
}

/// The container's attributes.
struct Global {
    name: String,
    availability: bool,
    available_doc: String,
    needed: TokenStream,
    context: Option<Type>,
}

fn global(input: &DeriveInput) -> syn::Result<Global> {
    let (mut name, mut availability, mut available_doc) = (None, false, String::new());
    let mut standard_doc = None;
    let mut needed = quote! { ::atria_core::definition::Needed::ByReference };
    let mut context = None;
    attrs::parse(&input.attrs, VIEW, |meta| {
        if meta.path.is_ident("global") {
            name = Some(attrs::string(meta)?);
        } else if meta.path.is_ident("availability") {
            availability = true;
            if meta.input.peek(syn::Token![=]) {
                let backend = attrs::string(meta)?;
                standard_doc = Some(format!(
                    "Whether the service reaches {backend}; the rest is empty while it doesn't."
                ));
            }
        } else if meta.path.is_ident("available_doc") {
            available_doc = attrs::string(meta)?;
        } else if meta.path.is_ident("needed") {
            needed = quote! { ::atria_core::definition::Needed::Always };
        } else if meta.path.is_ident("needed_with") {
            let kind = attrs::string(meta)?;
            needed = quote! { ::atria_core::definition::Needed::WithKind(#kind) };
        } else if meta.path.is_ident("context") {
            context = Some(meta.value()?.parse()?);
        } else {
            return Err(meta.error(
                "unknown `view` attribute: a view takes `global`, `availability` (`= \"Backend\"` \
                 for the standard doc), `available_doc`, `needed`, `needed_with` and `context`",
            ));
        }
        Ok(())
    })?;
    let name = name.ok_or_else(|| {
        syn::Error::new_spanned(&input.ident, "`#[view(global = \"Name\")]` is required")
    })?;
    if let Some(standard) = standard_doc {
        if !available_doc.is_empty() {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "`availability = \"…\"` writes the doc: leave out `available_doc`",
            ));
        }
        available_doc = standard;
    }
    if !available_doc.is_empty() && !availability {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "`available_doc` is for a view with `availability`",
        ));
    }
    Ok(Global {
        name,
        availability,
        available_doc,
        needed,
        context,
    })
}

/// That each `from` names another field of the view that is `watched` or has a `rate`.
fn check_from(fields: &[Field]) -> syn::Result<()> {
    for field in fields {
        let Read::From(target) = &field.read else {
            continue;
        };
        let counted = fields
            .iter()
            .find(|other| other.ident == *target)
            .is_some_and(|other| matches!(other.read, Read::Watched | Read::Rate(_)));
        if !counted {
            return Err(syn::Error::new_spanned(
                target,
                "`from` names another field of this view that is `watched` or has a `rate`",
            ));
        }
    }
    Ok(())
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let ident = &input.ident;
    let global = global(input)?;
    let doc = attrs::required_doc(&input.attrs, ident)?;
    let fields = attrs::named_fields(input, "View")?
        .named
        .iter()
        .map(Field::parse)
        .collect::<syn::Result<Vec<_>>>()?;
    check_from(&fields)?;
    // with availability, `available` and `availability` come first
    let mut index = if global.availability { 2 } else { 0 };
    let mut parts = Vec::new();
    for field in &fields {
        parts.push(field_parts(field, &global.name, &input.vis, index));
        index += if field.optional { 2 } else { 1 };
    }
    let pushes = parts.iter().map(|part| &part.pushes);
    let diffs = parts.iter().map(|part| &part.diff);
    let constants = parts.iter().map(|part| &part.constant);
    let checks = parts.iter().map(|part| &part.check);
    let name = &global.name;
    let availability = if global.availability {
        let available_doc = &global.available_doc;
        quote! { ::std::option::Option::Some(#available_doc) }
    } else {
        quote! { ::std::option::Option::None }
    };
    let needed = &global.needed;
    let context = global.context.as_ref().map_or_else(
        || quote! { () },
        |context| quote_spanned! {context.span()=> #context },
    );
    let constants = parts
        .iter()
        .any(|part| !part.constant.is_empty())
        .then(|| quote! { impl #ident { #(#constants)* } });
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::definition::View for #ident {
            type Context = #context;
            const GLOBAL: &'static str = #name;
            const DOC: &'static str = #doc;
            const AVAILABILITY: ::std::option::Option<&'static str> = #availability;
            const NEEDED: ::atria_core::definition::Needed = #needed;

            fn properties(
                properties: &mut ::std::vec::Vec<::atria_core::definition::PropertyDef>,
                declarations: &mut ::atria_core::definition::Declarations,
            ) {
                #(#pushes)*
            }

            fn diff(
                &self,
                previous: ::std::option::Option<&Self>,
                set: &mut dyn ::std::ops::FnMut(usize, ::atria_core::definition::Value),
            ) {
                #(#diffs)*
            }
        }

        #constants

        const _: () = {
            #(#checks)*
        };
    })
}

/// The constant of a field whose reads count for itself: `watched` or `rate`.
fn read_constant(
    field: &Field,
    global: &str,
    vis: &syn::Visibility,
    value_index: usize,
) -> TokenStream {
    if !matches!(field.read, Read::Watched | Read::Rate(_)) {
        return TokenStream::new();
    }
    let name = &field.name;
    let constant = constant_of(&field.ident);
    let doc = format!("The reads of `{name}`, for `Needs::reads` and `Needs::rate` in `work`.");
    quote! {
        #[doc = #doc]
        #vis const #constant: ::atria_core::definition::PropertyId =
            ::atria_core::definition::PropertyId::new(#global, #value_index);
    }
}

fn constant_of(ident: &Ident) -> Ident {
    format_ident!(
        "{}",
        ident.to_string().trim_start_matches("r#").to_uppercase()
    )
}

/// Whether the field is a copy of another that its reads count for.
const fn copy_of(field: &Field) -> bool {
    matches!(field.read, Read::From(_))
}

/// What a read of the field or its `has-…` property tells the service: `copy` for the field
/// itself when it copies another.
fn read_def(field: &Field, copy: bool) -> TokenStream {
    let (property, rate) = match &field.read {
        Read::Not => return quote! { ::std::option::Option::None },
        Read::From(target) => {
            let target = constant_of(target);
            (
                quote! { Self::#target },
                quote! { ::std::option::Option::None },
            )
        }
        Read::Watched => {
            let own = constant_of(&field.ident);
            (
                quote! { Self::#own },
                quote! { ::std::option::Option::None },
            )
        }
        Read::Rate(milliseconds) => {
            let own = constant_of(&field.ident);
            let ask = format!("{}-every", field.name);
            (
                quote! { Self::#own },
                quote! {
                    ::std::option::Option::Some(::atria_core::definition::RateDef {
                        default: ::atria_core::definition::__private::Duration::from_millis(
                            #milliseconds,
                        ),
                        ask: #ask,
                    })
                },
            )
        }
    };
    quote! {
        ::std::option::Option::Some(::atria_core::definition::ReadDef {
            property: #property,
            rate: #rate,
            copy: #copy,
        })
    }
}

fn field_parts(field: &Field, global: &str, vis: &syn::Visibility, index: usize) -> Parts {
    let Field {
        ident: member,
        name,
        ty,
        doc,
        ..
    } = field;
    let mut parts = Parts::default();
    let value_index = if field.optional { index + 1 } else { index };
    parts.constant = read_constant(field, global, vis, value_index);
    let read = read_def(field, copy_of(field));
    let has_read = read_def(field, false);
    let list = list(field, &mut parts.check);
    let long = field.long;
    let activity = activity_element(field);
    if field.optional {
        let (has, has_doc) = has_of(name, field.has_doc.as_deref());
        parts.pushes.extend(quote! {
            properties.push(::atria_core::definition::PropertyDef {
                name: #has,
                doc: ::atria_core::definition::__private::Cow::Borrowed(#has_doc),
                slint_type: ::atria_core::definition::__private::Cow::Borrowed("bool"),
                read: #has_read,
                list: ::std::option::Option::None,
                long: false,
                activity: #activity,
            });
        });
        parts.diff = quote! {
            // a method, not `!=`: clippy's float_cmp refuses the operator on a float field
            if previous.is_none_or(|previous| {
                ::std::cmp::PartialEq::ne(&previous.#member, &self.#member)
            }) {
                if previous.is_none_or(|previous| {
                    previous.#member.is_some() != self.#member.is_some()
                }) {
                    set(#index, ::atria_core::definition::Value::Bool(self.#member.is_some()));
                }
                set(
                    #value_index,
                    ::atria_core::definition::__private::optional(self.#member.as_ref()),
                );
            }
        };
    } else {
        parts.diff = quote! {
            if previous.is_none_or(|previous| {
                ::std::cmp::PartialEq::ne(&previous.#member, &self.#member)
            }) {
                set(#index, ::atria_core::definition::Shape::to_value(&self.#member));
            }
        };
    }
    parts.pushes.extend(quote_spanned! {ty.span()=>
        <#ty as ::atria_core::definition::Shape>::declare(declarations);
        properties.push(::atria_core::definition::PropertyDef {
            name: #name,
            doc: ::atria_core::definition::__private::Cow::Borrowed(#doc),
            slint_type: <#ty as ::atria_core::definition::Shape>::slint_type(),
            read: #read,
            list: #list,
            long: #long,
            activity: #activity,
        });
    });
    parts
}

/// The element of the activity that fills the field, as an `Option<&'static str>`.
fn activity_element(field: &Field) -> TokenStream {
    field.activity.as_ref().map_or_else(
        || quote! { ::std::option::Option::None },
        |ty| {
            quote_spanned! {ty.span()=>
                ::std::option::Option::Some(<#ty as ::atria_core::definition::Activity>::ELEMENT)
            }
        },
    )
}

/// The field's `ListDef`, with the compile-time checks of its rows added to `checks`.
fn list(field: &Field, checks: &mut TokenStream) -> TokenStream {
    let row = match attrs::vec_inner(&field.ty) {
        Some(row) if !field.optional => row,
        _ => return quote! { ::std::option::Option::None },
    };
    if let Some(key) = &field.key {
        let rust = key.to_string();
        let fallback = attrs::kebab_field(key);
        checks.extend(quote_spanned! {key.span()=>
            assert!(
                <#row as ::atria_core::definition::Shape>::IS_STRUCT,
                "a list with a `key` holds structs",
            );
            // the key is a field of the row: a typo doesn't compile
            let _key: fn(&#row) = |row| {
                let _key = &row.#key;
            };
        });
        return quote! {
            ::std::option::Option::Some(::atria_core::definition::ListDef::Keyed(
                ::atria_core::definition::__private::key::<#row>(#rust, #fallback),
            ))
        };
    }
    if field.by_position {
        return quote! {
            ::std::option::Option::Some(::atria_core::definition::ListDef::ByPosition)
        };
    }
    checks.extend(quote_spanned! {field.ident.span()=>
        assert!(
            !<#row as ::atria_core::definition::Shape>::IS_STRUCT,
            "a list of structs needs `key = <row field>` or `by_position`",
        );
    });
    quote! { ::std::option::Option::Some(::atria_core::definition::ListDef::Items) }
}
