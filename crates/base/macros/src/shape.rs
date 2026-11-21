//! `#[derive(Shape)]`.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, Ident, Type};

use crate::attrs;

const SHAPE: &str = "shape";

/// A struct field as the Shape derive reads it.
struct Field {
    ident: Ident,
    /// Its Slint name.
    name: String,
    /// The field's type, the `T` of an `Option<T>`.
    ty: Type,
    optional: bool,
    doc: String,
    note: Option<String>,
    has_doc: Option<String>,
}

impl Field {
    fn parse(field: &syn::Field) -> syn::Result<Self> {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new_spanned(field, "fields must be named"))?;
        let doc = attrs::required_doc(&field.attrs, &ident)?;
        let mut name = attrs::kebab_field(&ident);
        let (mut note, mut has_doc) = (None, None);
        attrs::parse(&field.attrs, SHAPE, |meta| {
            if meta.path.is_ident("rename") {
                name = attrs::string(meta)?;
            } else if meta.path.is_ident("note") {
                note = Some(attrs::string(meta)?);
            } else if meta.path.is_ident("has_doc") {
                has_doc = Some(attrs::string(meta)?);
            } else {
                return Err(meta.error(
                    "unknown `shape` attribute: a field takes `rename`, `note` and `has_doc`",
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
        Ok(Self {
            ident,
            name,
            ty,
            optional,
            doc,
            note,
            has_doc,
        })
    }
}

/// The name of the `bool` that says whether an `Option` field holds a value, and its doc.
pub(crate) fn has_of(name: &str, has_doc: Option<&str>) -> (String, String) {
    (
        format!("has-{name}"),
        has_doc.map_or_else(|| format!("Whether `{name}` is known."), str::to_owned),
    )
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    attrs::no_generics(input)?;
    let (mut name, mut transparent) = (None, false);
    attrs::parse(&input.attrs, SHAPE, |meta| {
        if meta.path.is_ident("name") {
            name = Some(attrs::string(meta)?);
        } else if meta.path.is_ident("transparent") {
            transparent = true;
        } else {
            return Err(meta.error("unknown `shape` attribute: it takes `name` or `transparent`"));
        }
        Ok(())
    })?;
    let ident = &input.ident;
    if transparent {
        return newtype(input, name.is_some());
    }
    let name = name.unwrap_or_else(|| ident.to_string().trim_start_matches("r#").to_owned());
    let doc = attrs::doc(&input.attrs);
    match &input.data {
        Data::Struct(_) => {
            let fields = attrs::named_fields(input, "Shape")?
                .named
                .iter()
                .map(Field::parse)
                .collect::<syn::Result<Vec<_>>>()?;
            Ok(structure(ident, &name, &doc, &fields))
        }
        Data::Enum(data) => enumeration(ident, &name, &doc, data),
        Data::Union(_) => Err(syn::Error::new_spanned(
            ident,
            "`Shape` doesn't take a union",
        )),
    }
}

fn newtype(input: &DeriveInput, named: bool) -> syn::Result<TokenStream> {
    let ident = &input.ident;
    let inner = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 && !named => {
                fields.unnamed.iter().next().map(|field| &field.ty)
            }
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| {
        syn::Error::new_spanned(
            ident,
            "`#[shape(transparent)]` is for a tuple struct of one field, without a name",
        )
    })?;
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::definition::Shape for #ident {
            const IS_STRUCT: bool = <#inner as ::atria_core::definition::Shape>::IS_STRUCT;

            fn slint_type() -> ::std::borrow::Cow<'static, str> {
                <#inner as ::atria_core::definition::Shape>::slint_type()
            }

            fn declare(declarations: &mut ::atria_core::definition::Declarations) {
                <#inner as ::atria_core::definition::Shape>::declare(declarations);
            }

            fn to_value(&self) -> ::atria_core::definition::Value {
                ::atria_core::definition::Shape::to_value(&self.0)
            }

            fn from_value(
                value: &::atria_core::definition::Value,
            ) -> ::std::option::Option<Self> {
                <#inner as ::atria_core::definition::Shape>::from_value(value).map(Self)
            }

            fn slint_field(field: &str) -> ::std::option::Option<&'static str> {
                <#inner as ::atria_core::definition::Shape>::slint_field(field)
            }
        }
    })
}

fn structure(ident: &Ident, name: &str, doc: &str, fields: &[Field]) -> TokenStream {
    let dependencies = fields.iter().map(|field| {
        let ty = &field.ty;
        quote! { <#ty as ::atria_core::definition::Shape>::declare(declarations); }
    });
    let rows = fields.iter().map(row);
    let entries = fields.iter().map(entry);
    let reads = fields.iter().map(read);
    let names = fields.iter().map(|field| {
        let (rust, slint) = (
            field.ident.to_string().trim_start_matches("r#").to_owned(),
            &field.name,
        );
        quote! { #rust => ::std::option::Option::Some(#slint), }
    });
    quote! {
        #[automatically_derived]
        impl ::atria_core::definition::Shape for #ident {
            const IS_STRUCT: bool = true;

            fn slint_type() -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(#name)
            }

            fn declare(declarations: &mut ::atria_core::definition::Declarations) {
                if declarations.contains(#name) {
                    return;
                }
                #(#dependencies)*
                let mut text = ::atria_core::definition::__private::begin("struct", #doc, #name);
                #(#rows)*
                text.push('}');
                declarations.push(#name, text);
            }

            fn to_value(&self) -> ::atria_core::definition::Value {
                ::atria_core::definition::Value::Struct(::std::vec![#(#entries)*])
            }

            fn from_value(
                value: &::atria_core::definition::Value,
            ) -> ::std::option::Option<Self> {
                ::std::option::Option::Some(Self { #(#reads)* })
            }

            fn slint_field(field: &str) -> ::std::option::Option<&'static str> {
                match field {
                    #(#names)*
                    _ => ::std::option::Option::None,
                }
            }
        }
    }
}

/// The declaration of a field: one Slint field, or two for an `Option`.
fn row(field: &Field) -> TokenStream {
    let ty = &field.ty;
    let (name, doc) = (&field.name, &field.doc);
    let note = field.note.as_ref().map_or_else(
        || quote! { ::std::option::Option::None },
        |note| quote! { ::std::option::Option::Some(#note) },
    );
    let value = quote! {
        ::atria_core::definition::__private::struct_field(
            &mut text,
            #note,
            #doc,
            #name,
            &<#ty as ::atria_core::definition::Shape>::slint_type(),
        );
    };
    if !field.optional {
        return value;
    }
    let (has, has_doc) = has_of(name, field.has_doc.as_deref());
    quote! {
        ::atria_core::definition::__private::struct_field(
            &mut text,
            ::std::option::Option::None,
            #has_doc,
            #has,
            "bool",
        );
        #value
    }
}

/// The entries a field adds to the struct's value.
fn entry(field: &Field) -> TokenStream {
    let (member, name) = (&field.ident, &field.name);
    if !field.optional {
        return quote! {
            (
                ::std::borrow::Cow::Borrowed(#name),
                ::atria_core::definition::Shape::to_value(&self.#member),
            ),
        };
    }
    let (has, _) = has_of(name, None);
    quote! {
        (
            ::std::borrow::Cow::Borrowed(#has),
            ::atria_core::definition::Value::Bool(self.#member.is_some()),
        ),
        (
            ::std::borrow::Cow::Borrowed(#name),
            ::atria_core::definition::__private::optional(self.#member.as_ref()),
        ),
    }
}

/// A field's initializer, read from the struct's value.
fn read(field: &Field) -> TokenStream {
    let (member, name, ty) = (&field.ident, &field.name, &field.ty);
    if !field.optional {
        return quote! {
            #member: <#ty as ::atria_core::definition::Shape>::from_value(value.field(#name)?)?,
        };
    }
    let (has, _) = has_of(name, None);
    quote! {
        #member: if value.field(#has)?.as_bool()? {
            ::std::option::Option::Some(
                <#ty as ::atria_core::definition::Shape>::from_value(value.field(#name)?)?,
            )
        } else {
            ::std::option::Option::None
        },
    }
}

fn enumeration(
    ident: &Ident,
    name: &str,
    doc: &str,
    data: &syn::DataEnum,
) -> syn::Result<TokenStream> {
    let mut variants = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                variant,
                "`Shape` on an enum takes unit variants only",
            ));
        }
        let mut slint = attrs::kebab_ident(&variant.ident);
        attrs::parse(&variant.attrs, SHAPE, |meta| {
            if meta.path.is_ident("rename") {
                slint = attrs::string(meta)?;
                Ok(())
            } else {
                Err(meta.error("unknown `shape` attribute: a variant takes `rename`"))
            }
        })?;
        variants.push((&variant.ident, slint, attrs::doc(&variant.attrs)));
    }
    let rows = variants.iter().map(|(_, slint, variant_doc)| {
        quote! {
            ::atria_core::definition::__private::enum_variant(&mut text, #variant_doc, #slint);
        }
    });
    let to_value = variants
        .iter()
        .map(|(variant, slint, _)| quote! { Self::#variant => #slint, });
    let from_value = variants.iter().map(|(variant, slint, _)| {
        quote! { #slint => ::std::option::Option::Some(Self::#variant), }
    });
    Ok(quote! {
        #[automatically_derived]
        impl ::atria_core::definition::AttemptTarget for #ident {}

        #[automatically_derived]
        impl ::atria_core::definition::Shape for #ident {
            fn slint_type() -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(#name)
            }

            fn declare(declarations: &mut ::atria_core::definition::Declarations) {
                if declarations.contains(#name) {
                    return;
                }
                let mut text = ::atria_core::definition::__private::begin("enum", #doc, #name);
                #(#rows)*
                text.push('}');
                declarations.push(#name, text);
            }

            fn to_value(&self) -> ::atria_core::definition::Value {
                ::atria_core::definition::Value::variant(
                    #name,
                    match self {
                        #(#to_value)*
                    },
                )
            }

            fn from_value(
                value: &::atria_core::definition::Value,
            ) -> ::std::option::Option<Self> {
                let ::atria_core::definition::Value::Enum { name, variant } = value else {
                    return ::std::option::Option::None;
                };
                if name != #name {
                    return ::std::option::Option::None;
                }
                match variant.as_ref() {
                    #(#from_value)*
                    _ => ::std::option::Option::None,
                }
            }
        }
    })
}
