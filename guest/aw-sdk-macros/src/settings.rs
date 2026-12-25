//! `#[derive(aw::Settings)]`: a hook's config fields marked `#[setting(…)]`
//! become settings in the component's `aw:metadata`, which flags and slash
//! commands can set.

use proc_macro2::{Span, TokenStream as TokenStream2};
use syn::meta::ParseNestedMeta;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Error, Expr, Fields, GenericArgument, Ident, Lit, LitStr, PathArguments, Token, Type};

use crate::config::rename;
use crate::metadata::section;
use crate::permissions::quote_json;

/// What `#[setting(…)]` says about one field.
#[derive(Default)]
struct Marks {
    key: Option<String>,
    doc: Option<String>,
    /// `flag` alone is `Some(None)`; `flag = "name"` names it.
    flag: Option<Option<String>>,
    runtime: bool,
    command: Option<Option<String>>,
    values: Option<Values>,
    one_of: Option<Vec<String>>,
    json: bool,
    /// The default, as JSON.
    default: Option<String>,
}

enum Values {
    Models,
    List(Vec<String>),
}

const EXPECTED: &str = "expected `flag`, `runtime`, `command`, `values`, `one_of`, `json`, `default`, `doc` or `key`, as in `#[setting(flag, runtime, command = \"model\")]`";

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
                ("flag", false) => marks.flag = Some(None),
                ("flag", true) => marks.flag = Some(Some(input.parse::<LitStr>()?.value())),
                ("runtime", false) => marks.runtime = true,
                ("command", false) => marks.command = Some(None),
                ("command", true) => marks.command = Some(Some(input.parse::<LitStr>()?.value())),
                ("json", false) => marks.json = true,
                ("doc", true) => marks.doc = Some(input.parse::<LitStr>()?.value()),
                ("key", true) => marks.key = Some(input.parse::<LitStr>()?.value()),
                ("values", true) => {
                    marks.values = Some(if input.peek(syn::token::Bracket) {
                        Values::List(strings(input)?)
                    } else {
                        let source: Ident = input.parse()?;
                        if source != "models" {
                            return Err(Error::new(
                                source.span(),
                                "`values` is `models`, for the models the hook lists, or a list such as `[\"a\", \"b\"]`",
                            ));
                        }
                        Values::Models
                    });
                }
                ("one_of", true) => marks.one_of = Some(strings(input)?),
                ("default", true) => marks.default = Some(default(&input.parse::<Expr>()?)?),
                _ => return Err(Error::new(name.span(), EXPECTED)),
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(marks)
    }
}

/// `["a", "b"]`.
pub(crate) fn strings(input: ParseStream) -> syn::Result<Vec<String>> {
    let content;
    syn::bracketed!(content in input);
    let items = content.parse_terminated(<LitStr as Parse>::parse, Token![,])?;
    Ok(items.iter().map(LitStr::value).collect())
}

/// A literal default as JSON: a string, number or `true`/`false`.
pub(crate) fn default(expr: &Expr) -> syn::Result<String> {
    let negative = matches!(expr, Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)));
    let lit = match expr {
        Expr::Lit(lit) => &lit.lit,
        Expr::Unary(unary) if negative => match &*unary.expr {
            Expr::Lit(lit) => &lit.lit,
            _ => return Err(Error::new(expr.span(), "a default is a literal")),
        },
        _ => {
            return Err(Error::new(
                expr.span(),
                "a default is a literal, such as `\"low\"`, `3` or `true`",
            ));
        }
    };
    let sign = if negative { "-" } else { "" };
    match lit {
        Lit::Str(text) if !negative => Ok(quote_json(&text.value())),
        Lit::Bool(value) if !negative => Ok(value.value.to_string()),
        Lit::Int(value) => Ok(format!("{sign}{}", value.base10_digits())),
        Lit::Float(value) => Ok(format!("{sign}{}", value.base10_digits())),
        _ => Err(Error::new(
            lit.span(),
            "a default is a string, a number or `true`/`false`",
        )),
    }
}

/// The last segment of a type's path and its first generic argument.
pub(crate) fn last_segment(ty: &Type) -> Option<(String, Option<&Type>)> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let argument = match &segment.arguments {
        PathArguments::AngleBracketed(arguments) => arguments.args.iter().find_map(|argument| match argument {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        }),
        _ => None,
    };
    Some((segment.ident.to_string(), argument))
}

/// Whether the type is a `Secret`, or an `Option` of one.
pub(crate) fn is_secret(ty: &Type) -> bool {
    match last_segment(ty) {
        Some((name, _)) if name == "Secret" => true,
        Some((name, Some(inner))) if name == "Option" => is_secret(inner),
        _ => false,
    }
}

/// The setting type of a field's Rust type, when it says.
fn type_of(ty: &Type) -> Option<&'static str> {
    let (name, argument) = last_segment(ty)?;
    Some(match name.as_str() {
        "String" | "str" => "\"string\"",
        "bool" => "\"bool\"",
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => "\"int\"",
        "f32" | "f64" => "\"float\"",
        "Value" => "\"json\"",
        "Option" => return type_of(argument?),
        _ => return None,
    })
}

/// The first paragraph of the doc comment, as one line.
pub(crate) fn doc_line(attrs: &[syn::Attribute]) -> String {
    let mut words = Vec::new();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("doc")) {
        if let syn::Meta::NameValue(pair) = &attr.meta
            && let Expr::Lit(lit) = &pair.value
            && let Lit::Str(text) = &lit.lit
        {
            let line = text.value();
            if line.trim().is_empty() && !words.is_empty() {
                break;
            }
            words.extend(line.split_whitespace().map(str::to_string));
        }
    }
    words.join(" ")
}

/// The key serde reads the field from: `#[serde(rename = "…")]`, else its
/// name under `rename_all`, its struct's rule. Every derive names keys with
/// it, so a setting always names a key the config declares.
pub(crate) fn field_key(field: &syn::Field, rename_all: Option<&str>) -> syn::Result<String> {
    if let Some(key) = serde_rename(field)? {
        return Ok(key);
    }
    let ident = field.ident.as_ref().map(Ident::to_string).unwrap_or_default();
    rename(
        rename_all.unwrap_or("snake_case"),
        ident.strip_prefix("r#").unwrap_or(&ident),
        false,
    )
}

/// The field's `#[serde(rename = "…")]`.
fn serde_rename(field: &syn::Field) -> syn::Result<Option<String>> {
    let mut key = None;
    for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                key = Some(meta.value()?.parse::<LitStr>()?.value());
            } else {
                skip_value(&meta)?;
            }
            Ok(())
        })?;
    }
    Ok(key)
}

/// The struct's `#[serde(rename_all = "…")]`, as serde applies it when it
/// reads the config.
fn serde_rename_all(attrs: &[syn::Attribute]) -> syn::Result<Option<String>> {
    let mut rule = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("rename_all") {
                return skip_value(&meta);
            }
            if meta.input.peek(Token![=]) {
                rule = Some(meta.value()?.parse::<LitStr>()?.value());
                return Ok(());
            }
            meta.parse_nested_meta(|side| {
                let value = side.value()?.parse::<LitStr>()?.value();
                if side.path.is_ident("deserialize") {
                    rule = Some(value);
                }
                Ok(())
            })
        })?;
    }
    Ok(rule)
}

/// Reads past the value of a `#[serde(…)]` item, if it has one.
fn skip_value(meta: &ParseNestedMeta) -> syn::Result<()> {
    if meta.input.peek(Token![=]) {
        meta.value()?.parse::<Expr>()?;
    } else if meta.input.peek(syn::token::Paren) {
        let content;
        syn::parenthesized!(content in meta.input);
        content.parse::<TokenStream2>()?;
    }
    Ok(())
}

fn is_name(name: &str, joiners: &[char]) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || joiners.contains(&c))
}

/// One marked field as a setting declaration.
fn setting(field: &syn::Field, rename_all: Option<&str>, marks: Marks, span: Span) -> syn::Result<String> {
    let ident = field
        .ident
        .as_ref()
        .ok_or_else(|| Error::new(span, "settings are named fields"))?;
    if is_secret(&field.ty) {
        return Err(Error::new(
            field.ty.span(),
            "a `Secret` cannot be a setting: secrets come from the manifest's config only, never from a flag or a command",
        ));
    }
    let key = match marks.key {
        Some(key) => key,
        None => field_key(field, rename_all)?,
    };
    let doc = marks.doc.unwrap_or_else(|| doc_line(&field.attrs));
    if doc.is_empty() {
        return Err(Error::new(
            ident.span(),
            "a setting needs a doc comment, or `doc = \"…\"`: it is the help its flag and `/set` show",
        ));
    }
    let ty = match (&marks.one_of, marks.json) {
        (Some(_), true) => return Err(Error::new(span, "a setting is `one_of` or `json`, not both")),
        (Some(values), false) => {
            if values.is_empty() {
                return Err(Error::new(span, "`one_of` lists the values the setting takes"));
            }
            let items: Vec<String> = values.iter().map(|value| quote_json(value)).collect();
            format!("{{\"enum\":[{}]}}", items.join(","))
        }
        (None, true) => "\"json\"".to_string(),
        (None, false) => type_of(&field.ty)
            .ok_or_else(|| {
                Error::new(
                    field.ty.span(),
                    "say what this setting takes: `one_of = [\"a\", \"b\"]` for a fixed set of words, or `json`",
                )
            })?
            .to_string(),
    };
    if let Some(Some(flag)) = &marks.flag
        && !(is_name(flag, &['-']) && !flag.ends_with('-') && !flag.contains("--"))
    {
        return Err(Error::new(
            span,
            format!("`{flag}` is not a flag name: use lowercase words joined by `-`"),
        ));
    }
    if let Some(Some(command)) = &marks.command
        && !is_name(command, &['-', '_'])
    {
        return Err(Error::new(
            span,
            format!("`{command}` is not a command name: use lowercase letters, digits, `-` and `_`, without the `/`"),
        ));
    }
    if marks.command.is_some() && !marks.runtime {
        return Err(Error::new(
            span,
            "a setting with a `command` changes while the session runs: add `runtime`",
        ));
    }
    let mut json = format!(
        "{{\"key\":{},\"doc\":{},\"type\":{ty}",
        quote_json(&key),
        quote_json(&doc)
    );
    if let Some(default) = &marks.default {
        json.push_str(&format!(",\"default\":{default}"));
    }
    match &marks.flag {
        Some(Some(flag)) => json.push_str(&format!(",\"flag\":{}", quote_json(flag))),
        Some(None) => json.push_str(",\"flag\":true"),
        None => {}
    }
    if marks.runtime {
        json.push_str(",\"runtime\":true");
    }
    match &marks.command {
        Some(Some(command)) => json.push_str(&format!(",\"command\":{}", quote_json(command))),
        Some(None) => json.push_str(",\"command\":true"),
        None => {}
    }
    match &marks.values {
        Some(Values::Models) => json.push_str(",\"values\":\"models\""),
        Some(Values::List(values)) => {
            let items: Vec<String> = values.iter().map(|value| quote_json(value)).collect();
            json.push_str(&format!(",\"values\":[{}]", items.join(",")));
        }
        None => {}
    }
    json.push('}');
    Ok(json)
}

/// The settings section of `input`'s marked fields.
pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let Data::Struct(data) = &input.data else {
        return Err(Error::new(
            input.ident.span(),
            "#[derive(aw::Settings)] goes on a hook's config struct",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(Error::new(input.ident.span(), "settings are named fields"));
    };
    let rename_all = serde_rename_all(&input.attrs)?;
    let mut settings = Vec::new();
    for field in &fields.named {
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("setting")) {
            let marks = match &attr.meta {
                syn::Meta::Path(_) => Marks::default(),
                _ => attr.parse_args::<Marks>()?,
            };
            settings.push(setting(field, rename_all.as_deref(), marks, attr.span())?);
        }
    }
    if settings.is_empty() {
        return Err(Error::new(
            input.ident.span(),
            "mark the fields that are settings with `#[setting(…)]`",
        ));
    }
    Ok(section(format!("{{\"aw\":1,\"settings\":[{}]}}", settings.join(","))))
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::*;

    fn json(input: TokenStream2) -> Result<String, String> {
        let input: DeriveInput = syn::parse2(input).expect("test input parses");
        let tokens = expand(&input).map_err(|error| error.to_string())?.to_string();
        let start = tokens.find("b\"").ok_or("no section")?;
        let end = tokens.rfind('"').ok_or("no section")?;
        Ok(tokens[start + 2..end].replace("\\\"", "\""))
    }

    #[test]
    fn marked_fields_become_settings() {
        let out = json(quote! {
            struct Llm {
                /// The model to use.
                ///
                /// Any id the provider knows.
                #[setting(flag, runtime, command = "model", values = models)]
                model: String,
                /// How hard it thinks.
                #[setting(flag = "effort", runtime, command, one_of = ["low", "high"], default = "low")]
                #[serde(rename = "reasoning_effort")]
                effort: Option<String>,
                /// Most tokens.
                #[setting(default = 1024)]
                max_tokens: u32,
                api_key: aw::Secret,
            }
        })
        .unwrap();
        assert_eq!(
            out,
            r#"{"aw":1,"settings":[{"key":"model","doc":"The model to use.","type":"string","flag":true,"runtime":true,"command":"model","values":"models"},{"key":"reasoning_effort","doc":"How hard it thinks.","type":{"enum":["low","high"]},"default":"low","flag":"effort","runtime":true,"command":true},{"key":"max_tokens","doc":"Most tokens.","type":"int","default":1024}]}"#
        );
    }

    /// The keys the derive called `expand` declares, in order.
    fn keys(expand: fn(&DeriveInput) -> syn::Result<TokenStream2>, input: &DeriveInput) -> Vec<String> {
        let tokens = expand(input).expect("test input expands").to_string();
        tokens
            .replace("\\\"", "\"")
            .split(r#"{"key":""#)
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn settings_and_config_name_keys_alike() {
        let cases = [
            (quote! {}, ["max_steps", "match", "own-name"]),
            (
                quote! { #[serde(rename_all = "kebab-case")] },
                ["max-steps", "match", "own-name"],
            ),
            (
                quote! { #[serde(rename_all = "SCREAMING_SNAKE_CASE")] },
                ["MAX_STEPS", "MATCH", "own-name"],
            ),
        ];
        for (rule, expected) in cases {
            let input: DeriveInput = syn::parse2(quote! {
                #[serde(deny_unknown_fields)]
                #rule
                struct Loop {
                    /// Steps.
                    #[setting(flag)]
                    max_steps: u32,
                    /// Match.
                    #[setting(flag)]
                    r#match: String,
                    /// Named by its field.
                    #[setting(flag)]
                    #[serde(rename = "own-name")]
                    other: String,
                }
            })
            .expect("test input parses");
            assert_eq!(keys(crate::config::expand, &input), expected);
            assert_eq!(keys(expand, &input), expected);
        }
    }

    #[test]
    fn only_the_name_serde_reads_counts() {
        for (rule, key) in [
            (
                quote! { rename_all(serialize = "camelCase", deserialize = "kebab-case") },
                "max-steps",
            ),
            (quote! { rename_all(serialize = "camelCase") }, "max_steps"),
        ] {
            let input: DeriveInput = syn::parse2(quote! {
                #[serde(#rule, deny_unknown_fields)]
                struct Loop { /// Steps.
                #[setting(flag)] max_steps: u32 }
            })
            .expect("test input parses");
            assert_eq!(keys(expand, &input), [key]);
        }
    }

    #[test]
    fn mistakes_are_explained() {
        let cases = [
            (
                quote! { struct S { /// K.
                #[setting(flag)] api_key: aw::Secret } },
                "a `Secret` cannot be a setting",
            ),
            (
                quote! { struct S { /// K.
                #[setting(flag)] key: Option<Secret> } },
                "a `Secret` cannot be a setting",
            ),
            (
                quote! { struct S { #[setting(flag)] model: String } },
                "needs a doc comment",
            ),
            (
                quote! { struct S { /// E.
                #[setting(flag)] effort: Effort } },
                "say what this setting takes",
            ),
            (
                quote! { struct S { /// M.
                #[setting(command = "m")] model: String } },
                "add `runtime`",
            ),
            (
                quote! { struct S { /// M.
                #[setting(flag = "Model")] model: String } },
                "not a flag name",
            ),
            (
                quote! { struct S { /// M.
                #[setting(fast)] model: String } },
                "expected `flag`",
            ),
            (quote! { struct S { model: String } }, "mark the fields"),
            (quote! { enum S { A } }, "config struct"),
        ];
        for (input, message) in cases {
            let out = json(input).unwrap_err();
            assert!(out.contains(message), "{out}");
        }
    }
}
