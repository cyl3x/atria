//! `#[derive(Event)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::DeriveInput;

use crate::attrs;
use crate::fields::{self, Field};

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let ident = &input.ident;
    let doc = attrs::required_doc(&input.attrs, ident)?;
    let passed: Vec<Field<'_>> = attrs::struct_fields(input, "Event")?
        .into_iter()
        .filter_map(Field::new)
        .collect();
    let name = attrs::kebab_ident(ident);
    let mut reply = false;
    let mut from_device = false;
    attrs::parse(&input.attrs, "event", |meta| {
        if meta.path.is_ident("reply") {
            reply = true;
            Ok(())
        } else if meta.path.is_ident("input") {
            from_device = true;
            Ok(())
        } else {
            Err(meta.error(
                "`#[event]` takes `reply` (the event answers the window that called) and \
                 `input` (someone's input at a device)",
            ))
        }
    })?;
    let declare = fields::declare(&passed);
    let values = fields::values(&passed);
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::definition::Event for #ident {
            const NAME: &'static str = #name;
            const DOC: &'static str = #doc;
            const REPLY: bool = #reply;
            const INPUT: bool = #from_device;

            fn arguments(
                arguments: &mut ::std::vec::Vec<::atria_core::definition::Argument>,
                declarations: &mut ::atria_core::definition::Declarations,
            ) {
                #declare
            }

            fn to_values(&self) -> ::std::vec::Vec<::atria_core::definition::Value> {
                #values
            }
        }
    })
}
