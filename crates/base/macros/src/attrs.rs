//! What the derives read from the input: doc comments, attributes, names in Slint's case, and the
//! type shapes that matter.

use proc_macro2::Span;
use syn::{
    Attribute, Expr, ExprLit, GenericArgument, Ident, Lit, LitStr, Meta, PathArguments, Type,
    meta::ParseNestedMeta,
};

/// The doc comment's lines joined with newlines, each without its leading space.
pub(crate) fn doc(attrs: &[Attribute]) -> String {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .filter_map(|attr| match &attr.meta {
            Meta::NameValue(pair) => match &pair.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(text),
                    ..
                }) => Some(text.value()),
                _ => None,
            },
            _ => None,
        })
        .map(|line| line.strip_prefix(' ').map_or(line.clone(), str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The doc comment of something a config author reads: an empty one is an error at `ident`.
pub(crate) fn required_doc(attrs: &[Attribute], ident: &Ident) -> syn::Result<String> {
    let doc = doc(attrs);
    if doc.is_empty() {
        return Err(syn::Error::new_spanned(
            ident,
            format!("`{ident}` needs a `///` doc comment: config authors read it"),
        ));
    }
    Ok(doc)
}

/// Runs `each` on every key of the attributes called `name`.
pub(crate) fn parse(
    attrs: &[Attribute],
    name: &str,
    mut each: impl FnMut(&ParseNestedMeta<'_>) -> syn::Result<()>,
) -> syn::Result<()> {
    for attr in attrs.iter().filter(|attr| attr.path().is_ident(name)) {
        attr.parse_nested_meta(|meta| each(&meta))?;
    }
    Ok(())
}

/// The string of `key = "…"`.
pub(crate) fn string(meta: &ParseNestedMeta<'_>) -> syn::Result<String> {
    Ok(meta.value()?.parse::<LitStr>()?.value())
}

/// The identifier of `key = name`.
pub(crate) fn ident(meta: &ParseNestedMeta<'_>) -> syn::Result<Ident> {
    meta.value()?.parse::<Ident>()
}

/// The milliseconds of `"2s"` or `"500ms"`, an error at `span` otherwise.
pub(crate) fn milliseconds(text: &str, span: Span) -> syn::Result<u64> {
    let parsed = match text.strip_suffix("ms") {
        Some(number) => number.parse().ok(),
        None => text
            .strip_suffix('s')
            .and_then(|number| number.parse::<u64>().ok())
            .and_then(|seconds| seconds.checked_mul(1000)),
    };
    parsed
        .filter(|milliseconds| *milliseconds > 0)
        .ok_or_else(|| {
            syn::Error::new(
                span,
                "a duration is a whole number of `ms` or `s` above 0, such as \"2s\"",
            )
        })
}

/// A field's name as Slint writes it: `threshold_supported` is `threshold-supported`.
pub(crate) fn kebab_field(ident: &Ident) -> String {
    ident.to_string().trim_start_matches("r#").replace('_', "-")
}

/// A type's or variant's name as Slint writes it: a hyphen before an uppercase letter that
/// follows a lowercase letter or a digit, and before a digit that follows a letter (`Ghz5` is
/// `ghz-5`). The same rule as core's, which names events after their global.
pub(crate) fn kebab_ident(ident: &Ident) -> String {
    let mut out = String::new();
    let mut previous: Option<char> = None;
    for c in ident.to_string().trim_start_matches("r#").chars() {
        let boundary = previous.is_some_and(|before| {
            (c.is_uppercase() && (before.is_lowercase() || before.is_ascii_digit()))
                || (c.is_ascii_digit() && before.is_alphabetic())
        });
        if boundary {
            out.push('-');
        }
        out.extend(c.to_lowercase());
        previous = Some(c);
    }
    out
}

/// The `T` of `name<T>`, when `ty` is a path ending in `name` with one type argument.
fn inner<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(path) = ty else { return None };
    let segment = path.path.segments.last()?;
    if segment.ident != name {
        return None;
    }
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    let mut arguments = arguments.args.iter();
    match (arguments.next(), arguments.next()) {
        (Some(GenericArgument::Type(inner)), None) => Some(inner),
        _ => None,
    }
}

/// The `T` of an `Option<T>`.
pub(crate) fn option_inner(ty: &Type) -> Option<&Type> {
    inner(ty, "Option")
}

/// The `T` of a `Vec<T>`.
pub(crate) fn vec_inner(ty: &Type) -> Option<&Type> {
    inner(ty, "Vec")
}

/// The fields of a struct with named fields, a unit struct's none, or an error saying what the
/// derive takes: a config reads the names, so a tuple struct is refused.
pub(crate) fn struct_fields<'a>(
    input: &'a syn::DeriveInput,
    derive: &str,
) -> syn::Result<Vec<&'a syn::Field>> {
    let syn::Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            format!("`{derive}` takes a struct"),
        ));
    };
    match &data.fields {
        syn::Fields::Named(fields) => Ok(fields.named.iter().collect()),
        syn::Fields::Unit => Ok(Vec::new()),
        syn::Fields::Unnamed(_) => {
            let name = &input.ident;
            Err(syn::Error::new_spanned(
                &data.fields,
                format!(
                    "`{name}` has unnamed fields: a config reads their names, so write \
                     `struct {name} {{ id: String }}`, or a unit struct for none"
                ),
            ))
        }
    }
}

/// The named fields of a struct, or an error saying what the derive takes.
pub(crate) fn named_fields<'a>(
    input: &'a syn::DeriveInput,
    derive: &str,
) -> syn::Result<&'a syn::FieldsNamed> {
    match &input.data {
        syn::Data::Struct(syn::DataStruct {
            fields: syn::Fields::Named(fields),
            ..
        }) => Ok(fields),
        _ => Err(syn::Error::new_spanned(
            &input.ident,
            format!("`{derive}` takes a struct with named fields"),
        )),
    }
}

/// An error unless `input` has no generics, which the derives don't carry into the impls.
pub(crate) fn no_generics(input: &syn::DeriveInput) -> syn::Result<()> {
    if input.generics.params.is_empty() {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            &input.generics,
            "the derive doesn't take generics",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(name: &str) -> String {
        kebab_ident(&Ident::new(name, Span::call_site()))
    }

    #[test]
    fn identifiers_are_kebab_cased_at_word_and_digit_boundaries() {
        assert_eq!(ident("PowerOff"), "power-off");
        assert_eq!(ident("Ghz5"), "ghz-5");
        assert_eq!(ident("Wpa2Psk"), "wpa-2-psk");
        assert_eq!(ident("ConnectAccessPoint"), "connect-access-point");
        assert_eq!(ident("Hdmi"), "hdmi");
    }

    #[test]
    fn fields_are_kebab_cased() {
        let field = |name: &str| kebab_field(&Ident::new_raw(name, Span::call_site()));
        assert_eq!(field("threshold_supported"), "threshold-supported");
        assert_eq!(field("type"), "type");
    }

    #[test]
    fn a_rate_is_whole_milliseconds_or_seconds() {
        let at = Span::call_site();
        assert_eq!(milliseconds("2s", at).ok(), Some(2000));
        assert_eq!(milliseconds("250ms", at).ok(), Some(250));
        for wrong in ["fast", "0s", "1.5s", "2"] {
            let message = milliseconds(wrong, at).err().map(|error| error.to_string());
            assert!(
                message.is_some_and(|message| message.contains("whole number")),
                "{wrong}"
            );
        }
    }
}
