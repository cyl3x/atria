//! The arguments of a callback, an ask, an activity or an event, from a struct's fields: one
//! generator for their declaration, their parsing from values and their values, so the four
//! derives can't disagree on a call.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Ident, Type};

use crate::attrs;

/// A field that a call passes.
pub(crate) struct Field<'a> {
    pub(crate) ident: &'a Ident,
    pub(crate) ty: &'a Type,
    /// Its Slint name.
    pub(crate) name: String,
}

impl<'a> Field<'a> {
    pub(crate) fn new(field: &'a syn::Field) -> Option<Self> {
        let ident = field.ident.as_ref()?;
        Some(Self {
            ident,
            ty: &field.ty,
            name: attrs::kebab_field(ident),
        })
    }
}

/// The statements that add each field's `Argument` and declare its type.
pub(crate) fn declare(fields: &[Field<'_>]) -> TokenStream {
    let pushes = fields.iter().map(|field| {
        let Field { ty, name, .. } = field;
        quote_spanned! {ty.span()=>
            <#ty as ::atria_core::definition::Shape>::declare(declarations);
            arguments.push(::atria_core::definition::Argument {
                name: #name,
                slint_type: <#ty as ::atria_core::definition::Shape>::slint_type(),
            });
        }
    });
    if fields.is_empty() {
        return quote! { let _none = (arguments, declarations); };
    }
    quote! { #(#pushes)* }
}

/// The body of a `parse(arguments: &[Value])` that builds `Self` from the fields in order, for
/// the callback `callback`; `rest` adds the initializers of fields a call doesn't pass.
pub(crate) fn parse(callback: &str, fields: &[Field<'_>], rest: &TokenStream) -> TokenStream {
    let count = fields.len();
    let bindings: Vec<Ident> = (0..count)
        .map(|index| format_ident!("argument_{index}"))
        .collect();
    let initializers = fields
        .iter()
        .zip(&bindings)
        .enumerate()
        .map(|(index, (field, binding))| {
            let Field { ident, ty, name } = field;
            let position = index + 1;
            quote_spanned! {ty.span()=>
                #ident: ::atria_core::definition::__private::argument::<#ty>(
                    #callback,
                    #position,
                    #name,
                    #binding,
                )?,
            }
        });
    quote! {
        let [#(#bindings),*] = arguments else {
            return ::std::result::Result::Err(::atria_core::definition::__private::arity(
                #callback,
                #count,
                arguments.len(),
            ));
        };
        ::std::result::Result::Ok(Self { #(#initializers)* #rest })
    }
}

/// The expression of the fields' values, in order.
pub(crate) fn values(fields: &[Field<'_>]) -> TokenStream {
    let values = fields.iter().map(|field| {
        let ident = field.ident;
        quote! { ::atria_core::definition::Shape::to_value(&self.#ident) }
    });
    quote! { ::std::vec![#(#values),*] }
}
