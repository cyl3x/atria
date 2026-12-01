//! `#[derive(FailureReason)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, ItemEnum, LitStr, Variant};

use crate::attrs;

/// The variants every failure reason starts with, in order, and the shared reason each stands for.
const SHARED: [(&str, &str); 6] = [
    ("Failed", "Failed"),
    ("Unavailable", "Unavailable"),
    ("NotFound", "NotFound"),
    ("NotAllowed", "NotAllowed"),
    ("TimedOut", "TimedOut"),
    ("Invalid", "Invalid"),
];

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let ident = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            ident,
            "`FailureReason` takes an enum of unit variants",
        ));
    };
    let mut name = None;
    attrs::parse(&input.attrs, "shape", |meta| {
        if meta.path.is_ident("name") {
            name = Some(attrs::string(meta)?);
        }
        Ok(())
    })?;
    let name = name.unwrap_or_else(|| ident.to_string());
    if !name.ends_with("FailureReason") {
        return Err(syn::Error::new_spanned(
            ident,
            "a failure reason is named `<Global>FailureReason`: its failure struct is named after it",
        ));
    }
    let mut names = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                variant,
                "`FailureReason` takes unit variants only",
            ));
        }
        let mut slint = attrs::kebab_ident(&variant.ident);
        attrs::parse(&variant.attrs, "shape", |meta| {
            if meta.path.is_ident("rename") {
                slint = attrs::string(meta)?;
            }
            Ok(())
        })?;
        names.push(slint);
    }
    for (at, (variant, _)) in SHARED.iter().enumerate() {
        if data
            .variants
            .iter()
            .nth(at)
            .is_none_or(|known| known.ident != variant)
        {
            let list: Vec<&str> = SHARED.iter().map(|(variant, _)| *variant).collect();
            return Err(syn::Error::new_spanned(
                ident,
                format!(
                    "a failure reason starts with the shared variants `{}`, in this order: \
                     `{variant}` is not at position {}",
                    list.join("`, `"),
                    at + 1
                ),
            ));
        }
    }
    let arms = SHARED.iter().map(|(variant, shared)| {
        let variant = quote::format_ident!("{variant}");
        let shared = quote::format_ident!("{shared}");
        quote! { ::atria_core::definition::Shared::#shared => Self::#variant, }
    });
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::actor::Reporting for #ident {}

        #[automatically_derived]
        impl ::atria_core::actor::Failing for #ident {}

        #[automatically_derived]
        impl ::atria_core::definition::FailureReason for #ident {
            const VARIANTS: &'static [&'static str] = &[#(#names),*];

            fn shared(shared: ::atria_core::definition::Shared) -> Self {
                match shared {
                    #(#arms)*
                }
            }
        }
    })
}

/// The six shared variants of `#[failure_reason]`: the attribute's key, the variant and its
/// standard doc.
const STANDARD: [(&str, &str, &str); 6] = [
    (
        "failed",
        "Failed",
        "It didn't work, and the service doesn't say why.",
    ),
    (
        "unavailable",
        "Unavailable",
        "The service isn't running, or went away meanwhile.",
    ),
    ("not_found", "NotFound", "What the call names isn't there."),
    (
        "not_allowed",
        "NotAllowed",
        "The call is refused: it isn't allowed now, or the service has no permission.",
    ),
    ("timed_out", "TimedOut", "It didn't end in time."),
    ("invalid", "Invalid", "The call's arguments are no good."),
];

/// `#[failure_reason]` on an enum of a service's own variants: puts the six shared variants
/// first, with standard docs, and derives what a failure reason needs. `key = "doc"` words one
/// shared variant's doc for the service.
pub(crate) fn attribute(arguments: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    let mut docs: [Option<String>; 6] = Default::default();
    let parser = syn::meta::parser(|meta| {
        let Some(at) = STANDARD
            .iter()
            .position(|(key, ..)| meta.path.is_ident(key))
        else {
            let keys: Vec<&str> = STANDARD.iter().map(|(key, ..)| *key).collect();
            return Err(meta.error(format!(
                "unknown `failure_reason` attribute: it takes `{}`, each a doc",
                keys.join("`, `")
            )));
        };
        let doc: LitStr = meta.value()?.parse()?;
        if let Some(slot) = docs.get_mut(at) {
            *slot = Some(doc.value());
        }
        Ok(())
    });
    syn::parse::Parser::parse2(parser, arguments)?;
    let mut input: ItemEnum = syn::parse2(item)?;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "`failure_reason` takes an enum without generics",
        ));
    }
    let shared = STANDARD
        .iter()
        .zip(&docs)
        .map(|((_, variant, standard), own)| {
            let variant = quote::format_ident!("{variant}");
            let doc = own.as_deref().unwrap_or(standard);
            let default = (variant == "Failed").then(|| quote! { #[default] });
            let doc = format!(" {doc}");
            syn::parse2::<Variant>(quote! {
                #[doc = #doc]
                #default
                #variant
            })
        })
        .collect::<syn::Result<Vec<Variant>>>()?;
    let own = std::mem::take(&mut input.variants);
    input.variants = shared.into_iter().chain(own).collect();
    Ok(quote! {
        #[derive(
            ::std::fmt::Debug,
            ::std::clone::Clone,
            ::std::marker::Copy,
            ::std::default::Default,
            ::std::cmp::PartialEq,
            ::std::cmp::Eq,
            ::atria_core::definition::Shape,
            ::atria_core::definition::FailureReason,
        )]
        #input
    })
}
