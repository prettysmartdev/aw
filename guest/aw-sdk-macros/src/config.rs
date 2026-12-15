//! `#[derive(aw::Config)]`: every key of a hook's config struct, with its
//! type, doc, default and whether it is required, in the component's
//! `aw:metadata`, so the host can check a manifest's config and tell the
//! model how to write it.

use proc_macro2::TokenStream as TokenStream2;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Error, Expr, Fields, Ident, LitStr, Token, Type};

use crate::permissions::quote_json;
use crate::settings::{default, doc_line, last_segment, serde_key, strings};

/// What `#[config(…)]` says about one field.
#[derive(Default)]
struct Marks {
    key: Option<String>,
    doc: Option<String>,
    /// The default, as JSON.
    default: Option<String>,
    default_doc: Option<String>,
    one_of: Option<Vec<String>>,
    json: bool,
    secret: bool,
    secrets: bool,
    hidden: bool,
}

const EXPECTED: &str = "expected `default`, `default_doc`, `one_of`, `any`, `json`, `secret`, `secrets`, `hidden`, `doc` or `key`, as in `#[config(default = 30000)]`";

impl Parse for Marks {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut marks = Marks::default();
        while !input.is_empty() {
            let name: Ident = input.parse()?;
            let has_value = input.peek(Token![=]);
            if has_value {
                input.parse::<Token![=]>()?;
            }
            match (name.to_string().as_str(), has_value) {
                ("json" | "any", false) => marks.json = true,
                ("secret", false) => marks.secret = true,
                ("secrets", false) => marks.secrets = true,
                ("hidden", false) => marks.hidden = true,
                ("doc", true) => marks.doc = Some(input.parse::<LitStr>()?.value()),
                ("key", true) => marks.key = Some(input.parse::<LitStr>()?.value()),
                ("default_doc", true) => marks.default_doc = Some(input.parse::<LitStr>()?.value()),
                ("one_of", true) => marks.one_of = Some(strings(input)?),
                ("default", true) => marks.default = Some(default_value(&input.parse::<Expr>()?)?),
                _ => return Err(Error::new(name.span(), EXPECTED)),
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(marks)
    }
}

/// A default as JSON: a literal, or a list of literals.
fn default_value(expr: &Expr) -> syn::Result<String> {
    match expr {
        Expr::Array(array) => {
            let items = array.elems.iter().map(default).collect::<syn::Result<Vec<_>>>()?;
            Ok(format!("[{}]", items.join(",")))
        }
        _ => default(expr),
    }
}

/// What `#[serde(…)]` says about a field, or about the struct.
#[derive(Default)]
struct Serde {
    /// `default` or `default = "…"`.
    default: Option<SerdeDefault>,
    skip: bool,
    flatten: bool,
    closed: bool,
    rename: Option<String>,
    rename_all: Option<String>,
}

enum SerdeDefault {
    /// `#[serde(default)]`: the type's `Default`.
    Bare,
    /// `#[serde(default = "f")]`: a function the derive cannot read, by
    /// its path.
    Function(String),
}

fn serde_marks(attrs: &[syn::Attribute]) -> syn::Result<Serde> {
    let mut marks = Serde::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            let is = |name: &str| meta.path.is_ident(name);
            if is("default") {
                marks.default = Some(if meta.input.peek(Token![=]) {
                    SerdeDefault::Function(meta.value()?.parse::<LitStr>()?.value())
                } else {
                    SerdeDefault::Bare
                });
                return Ok(());
            }
            if is("rename") || is("rename_all") {
                let value = meta.value()?.parse::<LitStr>()?.value();
                if is("rename") {
                    marks.rename = Some(value);
                } else {
                    rename(&value, "example", false)?;
                    marks.rename_all = Some(value);
                }
                return Ok(());
            }
            if is("deny_unknown_fields") {
                marks.closed = true;
            }
            if is("skip") || is("skip_deserializing") {
                marks.skip = true;
            } else if is("flatten") {
                marks.flatten = true;
            }
            if meta.input.peek(Token![=]) {
                meta.value()?.parse::<Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                let content;
                syn::parenthesized!(content in meta.input);
                content.parse::<TokenStream2>()?;
            }
            Ok(())
        })?;
    }
    Ok(marks)
}

/// Defaults that can be inferred syntactically from #[serde(default)].
fn inferred_default(ty: &Type) -> Option<&'static str> {
    let (name, argument) = last_segment(ty)?;
    Some(match name.as_str() {
        "String" => "\"\"",
        "bool" => "false",
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => "0",
        "f32" | "f64" => "0.0",
        "Vec" | "BTreeSet" | "HashSet" => "[]",
        "BTreeMap" | "HashMap" => "{}",
        "Option" | "Secret" | "Box" => return inferred_default(argument?),
        _ => return None,
    })
}

fn is_option(ty: &Type) -> bool {
    matches!(last_segment(ty), Some((name, _)) if name == "Option")
}

/// One field as a config key declaration, and a test that its declared
/// default is the one serde reads when that comes from a function; none
/// when serde never reads the field.
fn config_key(
    owner: &Ident,
    field: &syn::Field,
    container_default: bool,
    rename_all: Option<&str>,
    nested: bool,
) -> syn::Result<Option<(String, TokenStream2, Option<TokenStream2>)>> {
    let ident = field
        .ident
        .as_ref()
        .ok_or_else(|| Error::new(field.span(), "config keys are named fields"))?;
    let serde = serde_marks(&field.attrs)?;
    if serde.skip {
        return Ok(None);
    }
    let mut marks = Marks::default();
    for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("config")) {
        marks = match &attr.meta {
            syn::Meta::Path(_) => Marks::default(),
            _ => attr.parse_args::<Marks>()?,
        };
    }
    if serde.flatten {
        return Err(Error::new(
            ident.span(),
            "a flattened field hides its keys from `aw::Config`: declare them as fields of the config struct",
        ));
    }
    let name = ident.to_string();
    let key = match marks.key.take() {
        Some(key) => key,
        None => match serde_key(field)? {
            Some(key) => key,
            None => rename(
                rename_all.unwrap_or("snake_case"),
                name.strip_prefix("r#").unwrap_or(&name),
                false,
            )?,
        },
    };
    let doc = marks.doc.take().unwrap_or_else(|| doc_line(&field.attrs));
    if doc.trim().is_empty() {
        return Err(Error::new(
            ident.span(),
            "a config key needs a doc comment, or `#[config(doc = \"…\")]`: it is what the model and `aw inspect` are told of it",
        ));
    }
    let inferred = inferred_default(&field.ty);
    if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        return Err(Error::new(
            ident.span(),
            "a config key uses only ASCII letters, digits, '-' and '_'",
        ));
    }
    if nested && marks.hidden {
        return Err(Error::new(ident.span(), "only a top-level config key may be hidden"));
    }
    let ty = field_type(&field.ty, &marks)?;
    if marks.default.is_some() && marks.default_doc.is_some() {
        return Err(Error::new(ident.span(), "give `default` or `default_doc`, not both"));
    }
    let optional = is_option(&field.ty);
    let field_default = serde.default.or(container_default.then_some(SerdeDefault::Bare));
    let check = match (&marks.default, &field_default) {
        (Some(declared), Some(SerdeDefault::Function(path))) => {
            let path: syn::ExprPath = syn::parse_str(path)?;
            let test = quote::format_ident!(
                "__aw_config_default_{}_{}",
                owner,
                name.strip_prefix("r#").unwrap_or(&name)
            );
            Some(quote::quote! {
                #[cfg(test)]
                #[test]
                #[allow(non_snake_case)]
                fn #test() {
                    ::aw::__private::check_config_default(#key, &#path(), #declared);
                }
            })
        }
        _ => None,
    };
    let default = match (marks.default, &field_default) {
        (Some(default), _) => Some(default),
        (None, Some(SerdeDefault::Bare)) if !optional && marks.default_doc.is_none() => {
            let known = if marks.json || marks.one_of.is_some() {
                None
            } else {
                inferred
            };
            Some(known.map(str::to_string).ok_or_else(|| {
                Error::new(
                    ident.span(),
                    "say what `#[serde(default)]` gives for this key: `#[config(default = …)]`",
                )
            })?)
        }
        (None, Some(SerdeDefault::Function(_))) if marks.default_doc.is_none() => {
            return Err(Error::new(
                ident.span(),
                "`#[serde(default = \"…\")]` hides the default from the model: say it with `#[config(default = …)]`, or with `#[config(default_doc = \"…\")]` when it is worked out at run time",
            ));
        }
        _ => None,
    };
    let required = !optional && field_default.is_none();
    if required && (default.is_some() || marks.default_doc.is_some()) {
        return Err(Error::new(
            ident.span(),
            "a key with a default is not required: add `#[serde(default = \"…\")]` so serde uses it",
        ));
    }
    let before = format!("{{\"key\":{},\"doc\":{},\"type\":", quote_json(&key), quote_json(&doc));
    let mut after = String::new();
    if let Some(default) = default {
        after.push_str(&format!(",\"default\":{default}"));
    }
    if let Some(text) = &marks.default_doc {
        after.push_str(&format!(",\"default_doc\":{}", quote_json(text)));
    }
    if required {
        after.push_str(",\"required\":true");
    }
    if marks.hidden {
        after.push_str(",\"hidden\":true");
    }
    after.push('}');
    let entry = quote::quote! { ::aw::__private::Entry { before: #before, ty: &#ty, after: #after } };
    Ok(Some((key, entry, check)))
}

fn arguments(ty: &Type) -> Vec<&Type> {
    let Type::Path(path) = ty else { return Vec::new() };
    let Some(segment) = path.path.segments.last() else {
        return Vec::new();
    };
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Vec::new();
    };
    args.args
        .iter()
        .filter_map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .collect()
}

fn validate_secrets(ty: &Type) -> syn::Result<()> {
    if let Some((name, inner)) = last_segment(ty)
        && name == "Secret"
        && !matches!(inner.and_then(last_segment), Some((name, _)) if name == "String")
    {
        return Err(Error::new(ty.span(), "a secret is a string: use aw::Secret<String>"));
    }
    for arg in arguments(ty) {
        validate_secrets(arg)?;
    }
    Ok(())
}

/// Propagates secrets only to Value positions; everything still needs ConfigShape.
fn secret_values(ty: &Type) -> (TokenStream2, bool) {
    let plain = quote::quote! { <#ty as ::aw::ConfigShape>::SHAPE };
    let Some((name, _)) = last_segment(ty) else {
        return (plain, false);
    };
    if name == "Value" {
        return (quote::quote! { ::aw::__private::ConfigTy::Any { secrets: true } }, true);
    }
    let args = arguments(ty);
    let (index, wrapper) = match name.as_str() {
        "Option" | "Box" => (0, None),
        "Vec" | "BTreeSet" | "HashSet" => (0, Some(quote::quote! { List })),
        "BTreeMap" | "HashMap" => (1, Some(quote::quote! { Map })),
        _ => return (plain, false),
    };
    let Some(inner) = args.get(index) else {
        return (plain, false);
    };
    let (item, found) = secret_values(inner);
    let expr = match wrapper {
        Some(wrapper) => quote::quote! { ::aw::__private::ConfigTy::#wrapper(&#item) },
        None => item,
    };
    // Retain the trait check, notably the String-only map key requirement.
    (quote::quote! { { let _ = #plain; #expr } }, found)
}

fn field_type(ty: &Type, marks: &Marks) -> syn::Result<TokenStream2> {
    validate_secrets(ty)?;
    if marks.one_of.is_some() && (marks.json || marks.secret || marks.secrets)
        || marks.secret && (marks.json || marks.secrets)
    {
        return Err(Error::new(
            ty.span(),
            "choose one of `one_of`, `any` or `secret`; `secrets` only accompanies `any` or Value",
        ));
    }
    if marks.secret {
        let string = match last_segment(ty) {
            Some((name, _)) if name == "String" => true,
            Some((name, Some(inner))) if name == "Option" => {
                matches!(last_segment(inner), Some((name, _)) if name == "String")
            }
            _ => false,
        };
        if !string {
            return Err(Error::new(
                ty.span(),
                "`#[config(secret)]` needs String or Option<String>; use aw::Secret<String> inside the type",
            ));
        }
        return Ok(quote::quote! { ::aw::__private::ConfigTy::Secret });
    }
    if let Some(values) = &marks.one_of {
        let mut scalar = ty;
        while let Some((name, Some(inner))) = last_segment(scalar) {
            if name != "Option" && name != "Box" {
                break;
            }
            scalar = inner;
        }
        if matches!(last_segment(scalar), Some((name, _)) if matches!(name.as_str(), "Vec" | "BTreeSet" | "HashSet" | "BTreeMap" | "HashMap" | "Secret" | "Value" | "bool" | "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize" | "f32" | "f64"))
        {
            return Err(Error::new(
                ty.span(),
                "`one_of` describes a string or scalar enum field",
            ));
        }
        return enum_type(values, ty.span());
    }
    if marks.json {
        let secrets = marks.secrets;
        return Ok(quote::quote! { ::aw::__private::ConfigTy::Any { secrets: #secrets } });
    }
    if marks.secrets {
        let (expr, found) = secret_values(ty);
        if !found {
            return Err(Error::new(
                ty.span(),
                "`secrets` needs serde_json::Value in the field's type, or `#[config(any)]`",
            ));
        }
        return Ok(expr);
    }
    Ok(quote::quote! { <#ty as ::aw::ConfigShape>::SHAPE })
}

fn enum_type(values: &[String], span: proc_macro2::Span) -> syn::Result<TokenStream2> {
    let unique: std::collections::BTreeSet<_> = values.iter().collect();
    if values.is_empty() || unique.len() != values.len() {
        return Err(Error::new(span, "an enum needs a non-empty list of distinct values"));
    }
    let values = values.iter().map(|value| quote_json(value));
    Ok(quote::quote! { ::aw::__private::ConfigTy::Enum(&[#(#values),*]) })
}

/// Serde's field and variant rename rules differ (snake_case is already
/// the field spelling, PascalCase is already the variant spelling).
fn rename(rule: &str, name: &str, variant: bool) -> syn::Result<String> {
    let snake = || {
        let mut out = String::new();
        for (i, c) in name.chars().enumerate() {
            if i > 0 && c.is_uppercase() {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        }
        out
    };
    let pascal = || {
        let mut out = String::new();
        let mut upper = true;
        for c in name.chars() {
            if c == '_' {
                upper = true;
            } else {
                out.push(if upper { c.to_ascii_uppercase() } else { c });
                upper = false;
            }
        }
        out
    };
    let lower_first = |text: String| {
        let mut chars = text.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_lowercase(), chars.as_str()),
            None => text,
        }
    };
    Ok(match rule {
        "lowercase" => {
            if variant {
                name.to_ascii_lowercase()
            } else {
                name.to_string()
            }
        }
        "UPPERCASE" => name.to_ascii_uppercase(),
        "PascalCase" => {
            if variant {
                name.to_string()
            } else {
                pascal()
            }
        }
        "camelCase" => lower_first(if variant { name.to_string() } else { pascal() }),
        "snake_case" => {
            if variant {
                snake()
            } else {
                name.to_string()
            }
        }
        "SCREAMING_SNAKE_CASE" => if variant { snake() } else { name.to_string() }.to_ascii_uppercase(),
        "kebab-case" => if variant { snake() } else { name.to_string() }.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => if variant { snake() } else { name.to_string() }
            .to_ascii_uppercase()
            .replace('_', "-"),
        _ => {
            return Err(Error::new(
                proc_macro2::Span::call_site(),
                "unknown serde rename_all rule",
            ));
        }
    })
}

fn open(input: &DeriveInput) -> syn::Result<bool> {
    let mut open = false;
    for attr in input.attrs.iter().filter(|attr| attr.path().is_ident("config")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("open") {
                return Err(meta.error("only `#[config(open)]` goes on a struct"));
            }
            open = true;
            Ok(())
        })?;
    }
    Ok(open)
}

fn expand_type(input: &DeriveInput, nested: bool) -> syn::Result<TokenStream2> {
    if !input.generics.params.is_empty() {
        return Err(Error::new(
            input.generics.span(),
            "config declarations do not support generic types",
        ));
    }
    let name = &input.ident;
    let serde = serde_marks(&input.attrs)?;
    let open = open(input)?;
    let mut checks = Vec::new();
    let shape = match &input.data {
        Data::Struct(data) => {
            if open && (!nested || serde.closed) {
                return Err(Error::new(
                    name.span(),
                    if nested {
                        "choose exactly one of #[serde(deny_unknown_fields)] and #[config(open)]"
                    } else {
                        "aw refuses unknown config keys; add #[serde(deny_unknown_fields)]"
                    },
                ));
            }
            if !serde.closed && !open && (nested || !data.fields.is_empty()) {
                return Err(Error::new(
                    name.span(),
                    if nested {
                        format!(
                            "say whether `{name}` takes other keys: add #[serde(deny_unknown_fields)], or #[config(open)] for a free-form table"
                        )
                    } else {
                        "aw refuses unknown config keys; add #[serde(deny_unknown_fields)]".into()
                    },
                ));
            }
            let mut entries = Vec::new();
            let mut names = std::collections::BTreeSet::new();
            match &data.fields {
                Fields::Named(fields) => {
                    for field in &fields.named {
                        // An explicitly open struct is opaque, but its fields
                        // still obey the documentation and visibility rules.
                        if open {
                            let serde = serde_marks(&field.attrs)?;
                            if serde.flatten {
                                return Err(Error::new(field.span(), "flattened config fields are not supported"));
                            }
                            if serde.skip {
                                continue;
                            }
                            let mut marks = Marks::default();
                            for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("config")) {
                                marks = attr.parse_args()?;
                            }
                            if marks.hidden {
                                return Err(Error::new(field.span(), "only a top-level config key may be hidden"));
                            }
                            if marks.doc.unwrap_or_else(|| doc_line(&field.attrs)).trim().is_empty() {
                                return Err(Error::new(field.span(), "a config key needs a doc comment"));
                            }
                            continue;
                        }
                        if let Some((key, entry, check)) = config_key(
                            name,
                            field,
                            serde.default.is_some(),
                            serde.rename_all.as_deref(),
                            nested,
                        )? {
                            if !names.insert(key) {
                                return Err(Error::new(field.span(), "duplicate config key"));
                            }
                            entries.push(entry);
                            checks.extend(check);
                        }
                    }
                }
                Fields::Unit => {}
                Fields::Unnamed(_) => {
                    return Err(Error::new(
                        name.span(),
                        "config keys are named fields: give the struct named fields, or none",
                    ));
                }
            }
            if open {
                quote::quote! { ::aw::__private::ConfigTy::Any { secrets: false } }
            } else {
                quote::quote! { ::aw::__private::ConfigTy::Table(&[#(#entries),*]) }
            }
        }
        Data::Enum(data) if nested => {
            if open {
                return Err(Error::new(name.span(), "#[config(open)] goes on a struct"));
            }
            let mut values = Vec::new();
            for variant in &data.variants {
                if !matches!(variant.fields, Fields::Unit) {
                    return Err(Error::new(
                        variant.span(),
                        "ConfigShape supports only unit enum variants",
                    ));
                }
                let marks = serde_marks(&variant.attrs)?;
                if marks.skip {
                    continue;
                }
                let spelling = variant.ident.to_string();
                values.push(match marks.rename {
                    Some(name) => name,
                    None => match &serde.rename_all {
                        Some(rule) => rename(rule, spelling.strip_prefix("r#").unwrap_or(&spelling), true)?,
                        None => spelling.strip_prefix("r#").unwrap_or(&spelling).to_string(),
                    },
                });
            }
            enum_type(&values, name.span())?
        }
        _ => {
            return Err(Error::new(
                name.span(),
                "#[derive(aw::Config)] goes on a hook's config struct; ConfigShape also supports unit enums",
            ));
        }
    };
    let section = if nested {
        TokenStream2::new()
    } else {
        quote::quote! {
            const _: () = {
                const ENTRIES: &[::aw::__private::Entry] = match <#name as ::aw::ConfigShape>::SHAPE {
                    ::aw::__private::ConfigTy::Table(entries) => entries,
                    _ => &[],
                };
                // SAFETY: these are plain metadata bytes, read from the
                // file by the host. The fixed aw:metadata name has no linker
                // semantics; the macro author owns that invariant. A separate
                // file was rejected because it could be lost on distribution.
                #[cfg(target_family = "wasm")]
                #[allow(unsafe_code)]
                #[unsafe(link_section = "aw:metadata")]
                #[used]
                static METADATA: [u8; ::aw::__private::config_len(ENTRIES)] =
                    ::aw::__private::config_section(ENTRIES);
                // Evaluate the same const tree natively, including all bounds.
                const _: usize = ::aw::__private::config_len(ENTRIES);
            };
        }
    };
    Ok(quote::quote! {
        impl ::aw::ConfigShape for #name {
            const SHAPE: ::aw::__private::ConfigTy = #shape;
        }
        #section
        #(#checks)*
    })
}

pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    expand_type(input, false)
}

pub(crate) fn expand_shape(input: &DeriveInput) -> syn::Result<TokenStream2> {
    expand_type(input, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    #[test]
    fn defaults_from_functions_are_tested() {
        let input = syn::parse2(quote! {
            #[serde(deny_unknown_fields)]
            struct Retry {
                /// Tries.
                #[serde(default = "attempts")]
                #[config(default = 3)]
                attempts: u32,
            }
        })
        .unwrap();
        let tokens = expand(&input).unwrap().to_string();
        assert!(tokens.contains("fn __aw_config_default_Retry_attempts"), "{tokens}");
        assert!(
            tokens.contains("check_config_default (\"attempts\" , & attempts () , \"3\")"),
            "{tokens}"
        );
    }

    #[test]
    fn mistakes_are_explained() {
        let cases = [
            (quote! { struct S { model: String } }, false, "deny_unknown_fields"),
            (quote! { struct S { model: String } }, true, "say whether"),
            (
                quote! { #[config(open)] struct S { model: String } },
                false,
                "aw refuses unknown",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] #[config(open)] struct S; },
                true,
                "exactly one",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S<T> { model: T } },
                false,
                "generic",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { model: String } },
                false,
                "doc comment",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[serde(default = "t")] timeout: u64 } },
                false,
                "hides the default",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// E.
                #[serde(default)] #[config(one_of = ["a"])] effort: Effort } },
                false,
                "say what `#[serde(default)]` gives",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(default = 3)] timeout: u64 } },
                false,
                "is not required",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(fast)] timeout: u64 } },
                false,
                "expected `default`",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[serde(flatten)] rest: Rest } },
                false,
                "flattened",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S(u32); },
                false,
                "named fields",
            ),
            (quote! { enum S { A } }, false, "config struct"),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                token: aw::Secret<u64> } },
                false,
                "a secret is a string",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(secret)] token: Vec<String> } },
                false,
                "use aw::Secret<String> inside",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(secrets)] token: Vec<String> } },
                false,
                "needs serde_json::Value",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(hidden)] token: String } },
                true,
                "only a top-level",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(any, one_of = ["a"])] token: String } },
                false,
                "choose one",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(one_of = ["a"])] token: Vec<String> } },
                false,
                "scalar enum",
            ),
            (
                quote! { #[serde(deny_unknown_fields)] struct S { /// T.
                #[config(one_of = ["a", "a"])] token: String } },
                false,
                "distinct values",
            ),
            (quote! { enum S { A(String) } }, true, "unit enum"),
        ];
        for (input, nested, message) in cases {
            let input = syn::parse2(input).unwrap();
            let error = expand_type(&input, nested).unwrap_err().to_string();
            assert!(error.contains(message), "{error} (wanted {message})");
        }
    }

    #[test]
    fn serde_rename_rules_match_fields_and_variants() {
        for (rule, field, variant) in [
            ("lowercase", "cache_read", "cacheread"),
            ("UPPERCASE", "CACHE_READ", "CACHEREAD"),
            ("PascalCase", "CacheRead", "CacheRead"),
            ("camelCase", "cacheRead", "cacheRead"),
            ("snake_case", "cache_read", "cache_read"),
            ("SCREAMING_SNAKE_CASE", "CACHE_READ", "CACHE_READ"),
            ("kebab-case", "cache-read", "cache-read"),
            ("SCREAMING-KEBAB-CASE", "CACHE-READ", "CACHE-READ"),
        ] {
            assert_eq!(rename(rule, "cache_read", false).unwrap(), field);
            assert_eq!(rename(rule, "CacheRead", true).unwrap(), variant);
        }
    }
}
