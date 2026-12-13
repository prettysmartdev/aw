//! `#[derive(aw::Config)]`: every key of a hook's config struct, with its
//! type, doc, default and whether it is required, in the component's
//! `aw:metadata`, so the host can check a manifest's config and tell the
//! model how to write it.

use proc_macro2::TokenStream as TokenStream2;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Error, Expr, Fields, Ident, LitStr, Token, Type};

use crate::metadata::section;
use crate::permissions::quote_json;
use crate::settings::{default, doc_line, is_secret, last_segment, serde_key, strings};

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
    hidden: bool,
}

const EXPECTED: &str =
    "expected `default`, `default_doc`, `one_of`, `json`, `hidden`, `doc` or `key`, as in `#[config(default = 30000)]`";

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
                ("json", false) => marks.json = true,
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

/// The type of a field's Rust type, as JSON, and the default its
/// `Default` gives, when the type says.
fn type_of(ty: &Type) -> Option<(&'static str, Option<&'static str>)> {
    let (name, argument) = last_segment(ty)?;
    Some(match name.as_str() {
        "String" | "str" => ("\"string\"", Some("\"\"")),
        "bool" => ("\"bool\"", Some("false")),
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => ("\"int\"", Some("0")),
        "f32" | "f64" => ("\"float\"", Some("0.0")),
        "Value" => ("\"json\"", None),
        "Vec" | "BTreeSet" | "HashSet" => match last_segment(argument?) {
            Some((item, _)) if item == "String" => ("\"strings\"", Some("[]")),
            _ => ("\"json\"", Some("[]")),
        },
        "BTreeMap" | "HashMap" => ("\"json\"", Some("{}")),
        "Option" | "Secret" | "Box" => return type_of(argument?),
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
) -> syn::Result<Option<(String, Option<TokenStream2>)>> {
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
    let key = match marks.key {
        Some(key) => key,
        None => serde_key(field)?.unwrap_or_else(|| name.strip_prefix("r#").unwrap_or(&name).to_string()),
    };
    let doc = marks.doc.unwrap_or_else(|| doc_line(&field.attrs));
    if doc.is_empty() {
        return Err(Error::new(
            ident.span(),
            "a config key needs a doc comment, or `#[config(doc = \"…\")]`: it is what the model and `aw inspect` are told of it",
        ));
    }
    let inferred = type_of(&field.ty);
    let ty = match (&marks.one_of, marks.json) {
        (Some(_), true) => return Err(Error::new(ident.span(), "a config key is `one_of` or `json`, not both")),
        (Some(values), false) => {
            if values.is_empty() {
                return Err(Error::new(ident.span(), "`one_of` lists the values the key takes"));
            }
            let items: Vec<String> = values.iter().map(|value| quote_json(value)).collect();
            format!("{{\"enum\":[{}]}}", items.join(","))
        }
        (None, true) => "\"json\"".to_string(),
        (None, false) => inferred
            .map(|(ty, _)| ty.to_string())
            .ok_or_else(|| {
                Error::new(
                    field.ty.span(),
                    "say what this config key takes: `#[config(one_of = [\"a\", \"b\"])]` for a fixed set of words, or `#[config(json)]`",
                )
            })?,
    };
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
                inferred.and_then(|(_, default)| default)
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
    let mut json = format!(
        "{{\"key\":{},\"doc\":{},\"type\":{ty}",
        quote_json(&key),
        quote_json(&doc)
    );
    if let Some(default) = default {
        json.push_str(&format!(",\"default\":{default}"));
    }
    if let Some(text) = &marks.default_doc {
        json.push_str(&format!(",\"default_doc\":{}", quote_json(text)));
    }
    if required {
        json.push_str(",\"required\":true");
    }
    if is_secret(&field.ty) {
        json.push_str(",\"secret\":true");
    }
    if marks.hidden {
        json.push_str(",\"hidden\":true");
    }
    json.push('}');
    Ok(Some((json, check)))
}

/// The config section of `input`'s fields.
pub(crate) fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let Data::Struct(data) = &input.data else {
        return Err(Error::new(
            input.ident.span(),
            "#[derive(aw::Config)] goes on a hook's config struct",
        ));
    };
    let container_default = serde_marks(&input.attrs)?.default.is_some();
    let mut keys = Vec::new();
    let mut checks = Vec::new();
    match &data.fields {
        Fields::Named(fields) => {
            for field in &fields.named {
                if let Some((key, check)) = config_key(&input.ident, field, container_default)? {
                    keys.push(key);
                    checks.extend(check);
                }
            }
        }
        Fields::Unit => {}
        Fields::Unnamed(_) => {
            return Err(Error::new(
                input.ident.span(),
                "config keys are named fields: give the struct named fields, or none",
            ));
        }
    }
    let section = section(format!("{{\"aw\":1,\"config\":[{}]}}", keys.join(",")));
    Ok(quote::quote! { #section #(#checks)* })
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::*;

    fn json(input: TokenStream2) -> Result<String, String> {
        let input: DeriveInput = syn::parse2(input).expect("test input parses");
        let tokens = expand(&input).map_err(|error| error.to_string())?.to_string();
        let start = tokens.find("b\"").ok_or("no section")? + 2;
        let end = start + tokens[start..].find("\" ;").ok_or("no section")?;
        Ok(tokens[start..end].replace("\\\"", "\""))
    }

    #[test]
    fn every_field_becomes_a_config_key() {
        let out = json(quote! {
            #[serde(deny_unknown_fields)]
            struct Shell {
                /// The model to use.
                ///
                /// Any id the provider knows.
                model: String,
                /// The API key.
                api_key: aw::Secret<String>,
                /// The program and its arguments.
                #[config(default = ["sh", "-c"])]
                shell: Option<Vec<String>>,
                /// Most tokens.
                #[serde(default = "most")]
                #[config(default = 1024)]
                max_tokens: u32,
                /// Tools that run without asking.
                #[serde(default)]
                allow: BTreeSet<String>,
                /// Headers by host.
                #[serde(default)]
                headers: BTreeMap<String, BTreeMap<String, String>>,
                /// Who answers.
                #[serde(default, rename = "who")]
                #[config(one_of = ["deny", "client"], default = "deny")]
                approvals: Approvals,
                /// The agent.
                #[serde(default = "agent")]
                #[config(default_doc = "aw/<version>")]
                user_agent: String,
                /// Set by aw.
                #[config(hidden)]
                plugin: Option<Value>,
                #[serde(skip)]
                cache: RefCell<u32>,
            }
        })
        .unwrap();
        assert_eq!(
            out,
            r#"{"aw":1,"config":[{"key":"model","doc":"The model to use.","type":"string","required":true},{"key":"api_key","doc":"The API key.","type":"string","required":true,"secret":true},{"key":"shell","doc":"The program and its arguments.","type":"strings","default":["sh","-c"]},{"key":"max_tokens","doc":"Most tokens.","type":"int","default":1024},{"key":"allow","doc":"Tools that run without asking.","type":"strings","default":[]},{"key":"headers","doc":"Headers by host.","type":"json","default":{}},{"key":"who","doc":"Who answers.","type":{"enum":["deny","client"]},"default":"deny"},{"key":"user_agent","doc":"The agent.","type":"string","default_doc":"aw/<version>"},{"key":"plugin","doc":"Set by aw.","type":"json","hidden":true}]}"#
        );
    }

    #[test]
    fn defaults_from_functions_are_tested() {
        let input: DeriveInput = syn::parse2(quote! {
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
            tokens.contains(":: aw :: __private :: check_config_default (\"attempts\" , & attempts () , \"3\")"),
            "{tokens}"
        );
    }

    #[test]
    fn structs_without_keys_say_so() {
        assert_eq!(json(quote! { struct S; }).unwrap(), r#"{"aw":1,"config":[]}"#);
        assert_eq!(json(quote! { struct S {} }).unwrap(), r#"{"aw":1,"config":[]}"#);
    }

    #[test]
    fn mistakes_are_explained() {
        let cases = [
            (quote! { struct S { model: String } }, "needs a doc comment"),
            (
                quote! { struct S { /// E.
                effort: Effort } },
                "say what this config key takes",
            ),
            (
                quote! { struct S { /// T.
                #[serde(default = "t")] timeout: u64 } },
                "hides the default",
            ),
            (
                quote! { struct S { /// E.
                #[serde(default)] #[config(one_of = ["a"])] effort: Effort } },
                "say what `#[serde(default)]` gives",
            ),
            (
                quote! { struct S { /// T.
                #[config(default = 3)] timeout: u64 } },
                "is not required",
            ),
            (
                quote! { struct S { /// T.
                #[config(fast)] timeout: u64 } },
                "expected `default`",
            ),
            (
                quote! { struct S { /// T.
                #[serde(flatten)] rest: Rest } },
                "flattened",
            ),
            (quote! { struct S(u32); }, "named fields"),
            (quote! { enum S { A } }, "config struct"),
        ];
        for (input, message) in cases {
            let out = json(input).unwrap_err();
            assert!(out.contains(message), "{out}");
        }
    }
}
