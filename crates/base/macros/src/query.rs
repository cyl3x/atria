//! `#[derive(Query)]`.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{DeriveInput, Type};

use crate::attrs;
use crate::fields::{self, Field};

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let ident = &input.ident;
    let doc = attrs::required_doc(&input.attrs, ident)?;
    let mut answer: Option<Type> = None;
    let mut attempt = false;
    attrs::parse(&input.attrs, "query", |meta| {
        if meta.path.is_ident("answer") {
            answer = Some(meta.value()?.parse()?);
            Ok(())
        } else if meta.path.is_ident("attempt") {
            attempt = true;
            Ok(())
        } else {
            Err(meta
                .error("unknown `query` attribute: a query takes `answer = <Type>` and `attempt`"))
        }
    })?;
    let answer = answer.ok_or_else(|| {
        syn::Error::new_spanned(
            ident,
            format!("`{ident}` needs `#[query(answer = <Type>)]`: the type of its answer"),
        )
    })?;
    let mut passed: Vec<Field<'_>> = Vec::new();
    let mut scale: Option<&syn::Ident> = None;
    for field in attrs::struct_fields(input, "Query")? {
        let mut window_scale = false;
        attrs::parse(&field.attrs, "query", |meta| {
            if meta.path.is_ident("window_scale") {
                window_scale = true;
                Ok(())
            } else {
                Err(meta.error("unknown `query` attribute on a field: `window_scale`"))
            }
        })?;
        if window_scale {
            scale = field.ident.as_ref();
        } else {
            passed.extend(Field::new(field));
        }
    }
    let name = attrs::kebab_ident(ident);
    let marker = attempt_marker(attempt);
    let attempt = attempt_name(&name, attempt);
    let declare = fields::declare(&passed);
    let rest = scale.map_or_else(TokenStream::new, |scale| quote! { #scale: window_scale, });
    let scale_parameter = format_ident!(
        "{}",
        if scale.is_some() {
            "window_scale"
        } else {
            "_window_scale"
        }
    );
    let parse = fields::parse(&name, &passed, &rest);
    let values = fields::values(&passed);
    let hashes = passed
        .iter()
        .map(|field| field.ident)
        .chain(scale)
        .map(|member| {
            quote! { ::atria_core::definition::Shape::hash_value(&self.#member, state); }
        });
    let hash_body = if passed.is_empty() && scale.is_none() {
        quote! { let _none = state; }
    } else {
        quote! { #(#hashes)* }
    };
    let answer_type = quote_spanned! {answer.span()=> #answer };
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::definition::Query for #ident {
            type Answer = #answer_type;
            type Attempt = #marker;
            const NAME: &'static str = #name;
            const ATTEMPT: ::std::option::Option<&'static str> = #attempt;
            const DOC: &'static str = #doc;

            fn arguments(
                arguments: &mut ::std::vec::Vec<::atria_core::definition::Argument>,
                declarations: &mut ::atria_core::definition::Declarations,
            ) {
                <#answer as ::atria_core::definition::Shape>::declare(declarations);
                #declare
            }

            fn parse(
                arguments: &[::atria_core::definition::Value],
                #scale_parameter: f32,
            ) -> ::std::result::Result<Self, ::atria_core::definition::ArgumentError> {
                #parse
            }

            fn to_values(&self) -> ::std::vec::Vec<::atria_core::definition::Value> {
                #values
            }

            fn hash_query(&self, state: &mut dyn ::std::hash::Hasher) {
                #hash_body
            }
        }
    })
}

/// The query's `Attempt` type.
fn attempt_marker(attempt: bool) -> TokenStream {
    if attempt {
        quote! { ::atria_core::actor::HasAttempt }
    } else {
        quote! { ::atria_core::actor::NoAttempt }
    }
}

/// The query's `ATTEMPT` constant: the name of its attempt callback, when it has one.
fn attempt_name(name: &str, attempt: bool) -> TokenStream {
    if attempt {
        let callback = format!("{name}-attempt");
        quote! { ::std::option::Option::Some(#callback) }
    } else {
        quote! { ::std::option::Option::None }
    }
}
