//! `#[derive(Activity)]`.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::DeriveInput;
use syn::spanned::Spanned;

use crate::attrs;
use crate::fields::{self, Field};

const JOINS: &str = "`#[join(min)]`, `#[join(max)]`, `#[join(union)]` or `#[join(any)]`";

/// A parameter's `ParameterDef` and its fold in `join`.
fn parameter_parts(
    field: &syn::Field,
    parameter: &Field<'_>,
) -> syn::Result<(TokenStream, TokenStream)> {
    let member = parameter.ident;
    if parameter.name == "active" {
        return Err(syn::Error::new_spanned(
            member,
            "an activity's element has its own `active`: name the parameter otherwise",
        ));
    }
    let parameter_doc = attrs::required_doc(&field.attrs, member)?;
    let mut join = None;
    attrs::parse(&field.attrs, "join", |meta| {
        let kind = ["min", "max", "union", "any"]
            .into_iter()
            .find(|kind| meta.path.is_ident(kind))
            .ok_or_else(|| meta.error(format!("a parameter joins by {JOINS}")))?;
        if join.replace(kind).is_some() {
            return Err(meta.error("a parameter has one join"));
        }
        Ok(())
    })?;
    let join = join.ok_or_else(|| {
        syn::Error::new_spanned(
            member,
            format!(
                "`{member}` needs {JOINS}: the elements in several windows are joined per \
                 parameter"
            ),
        )
    })?;
    let (ty, name) = (parameter.ty, &parameter.name);
    let (variant, fold) = match join {
        "min" => (quote! { Min }, "join_min"),
        "max" => (quote! { Max }, "join_max"),
        "union" => (quote! { Union }, "join_union"),
        _ => (quote! { Any }, "join_any"),
    };
    // spanned at the field's type, so a join the type can't take points there
    let fold = syn::Ident::new(fold, ty.span());
    let push = quote_spanned! {ty.span()=>
        <#ty as ::atria_core::definition::Shape>::declare(declarations);
        parameters.push(::atria_core::definition::ParameterDef {
            name: #name,
            doc: #parameter_doc,
            slint_type: <#ty as ::atria_core::definition::Shape>::slint_type(),
            join: ::atria_core::definition::Join::#variant,
            default: ::atria_core::definition::Shape::to_value(&defaults.#member),
        });
    };
    let join = quote_spanned! {ty.span()=>
        #member: ::atria_core::definition::__private::#fold(self.#member, other.#member),
    };
    Ok((push, join))
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let ident = &input.ident;
    let doc = attrs::required_doc(&input.attrs, ident)?;
    let mut logic = false;
    attrs::parse(&input.attrs, "activity", |meta| {
        if meta.path.is_ident("logic") {
            logic = true;
            Ok(())
        } else {
            Err(meta.error("unknown `activity` attribute: an activity takes `logic`"))
        }
    })?;
    let mut passed = Vec::new();
    let mut pushes = Vec::new();
    let mut joins = Vec::new();
    for field in attrs::struct_fields(input, "Activity")? {
        let Some(parameter) = Field::new(field) else {
            continue;
        };
        let (push, join) = parameter_parts(field, &parameter)?;
        pushes.push(push);
        joins.push(join);
        passed.push(parameter);
    }
    let element = ident.to_string();
    let callback = format!("activity-{}", attrs::kebab_ident(ident));
    let parse = fields::parse(&callback, &passed, &TokenStream::new());
    let values = fields::values(&passed);
    let (parameters, join) = if passed.is_empty() {
        (
            quote! { let _none = (parameters, declarations); },
            quote! {
                fn join(self, _other: Self) -> Self {
                    self
                }
            },
        )
    } else {
        (
            quote! {
                let defaults = <Self as ::std::default::Default>::default();
                #(#pushes)*
            },
            quote! {
                fn join(self, other: Self) -> Self {
                    Self { #(#joins)* }
                }
            },
        )
    };
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::definition::Activity for #ident {
            const ELEMENT: &'static str = #element;
            const CALLBACK: &'static str = #callback;
            const DOC: &'static str = #doc;
            const LOGIC: bool = #logic;

            fn parameters(
                parameters: &mut ::std::vec::Vec<::atria_core::definition::ParameterDef>,
                declarations: &mut ::atria_core::definition::Declarations,
            ) {
                #parameters
            }

            fn parse(
                arguments: &[::atria_core::definition::Value],
            ) -> ::std::result::Result<Self, ::atria_core::definition::ArgumentError> {
                #parse
            }

            #join

            fn to_values(&self) -> ::std::vec::Vec<::atria_core::definition::Value> {
                #values
            }
        }
    })
}
