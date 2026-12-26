//! The arguments of `#[aw::hook]` and `#[aw::tools]`, and the `aw:metadata`
//! custom section they become: `permissions(…)`, `setup(…)`,
//! `commands(…)` and `outermost`.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Error, Ident, Lit, LitStr, Token, bracketed, parenthesized};

use crate::permissions::{Permissions, env, http, quote_json, strings};

/// The arguments: any of `permissions(…)`, `setup(…)` (repeatable, model
/// hooks), `commands(…)` (input hooks) and `outermost`, separated by commas.
#[derive(Default)]
pub(crate) struct Args {
    pub(crate) permissions: Option<Permissions>,
    pub(crate) setup: Vec<Setup>,
    pub(crate) commands: Option<(Span, Vec<(String, String)>)>,
    /// Where `setup(…)` is first written, for errors.
    pub(crate) setup_span: Option<Span>,
    /// Where `outermost` is written: the hook asks to stand above every
    /// other hook of its stack.
    pub(crate) outermost: Option<Span>,
}

/// One `setup(…)` preset: how `aw init` and `aw add` set the model hook up
/// for one provider.
pub(crate) struct Setup {
    id: String,
    label: String,
    model: String,
    pub(crate) models: Vec<String>,
    key: Option<(String, String)>,
    endpoint: Option<Endpoint>,
    http: Vec<String>,
    config: Vec<(String, String)>,
}

struct Endpoint {
    config: String,
    default: String,
    env: Option<String>,
}

const EXPECTED: &str = "expected `permissions(…)`, `setup(…)`, `commands(…)` or `outermost`, as in `permissions(http = [\"api.example.com:443\"])`";

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut args = Args::default();
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            let content;
            match key.to_string().as_str() {
                "permissions" => {
                    if args.permissions.is_some() {
                        return Err(Error::new(key.span(), "`permissions(…)` is given twice"));
                    }
                    parenthesized!(content in input);
                    args.permissions = Some(content.parse()?);
                }
                "setup" => {
                    parenthesized!(content in input);
                    let setup: Setup = content.parse()?;
                    if args.setup.iter().any(|known| known.id == setup.id) {
                        return Err(Error::new(
                            key.span(),
                            format!("the setup preset `{}` is given twice", setup.id),
                        ));
                    }
                    args.setup_span.get_or_insert(key.span());
                    args.setup.push(setup);
                }
                "commands" => {
                    if args.commands.is_some() {
                        return Err(Error::new(key.span(), "`commands(…)` is given twice"));
                    }
                    parenthesized!(content in input);
                    args.commands = Some((key.span(), commands(&content)?));
                }
                "outermost" => {
                    if args.outermost.replace(key.span()).is_some() {
                        return Err(Error::new(key.span(), "`outermost` is given twice"));
                    }
                }
                _ => return Err(Error::new(key.span(), EXPECTED)),
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(args)
    }
}

impl Parse for Setup {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let span = input.span();
        let mut id = None;
        let mut label = None;
        let mut model = None;
        let mut models = None;
        let mut key = None;
        let mut endpoint = None;
        let mut http_grants = Vec::new();
        let mut config = Vec::new();
        while !input.is_empty() {
            let name: Ident = input.parse()?;
            match name.to_string().as_str() {
                "key" => {
                    let content;
                    parenthesized!(content in input);
                    let fields = pairs(&content, &["env", "config"])?;
                    let env_name = field(&fields, "env", name.span())?;
                    env(&env_name)?;
                    key = Some((env_name.value(), field(&fields, "config", name.span())?.value()));
                }
                "endpoint" => {
                    let content;
                    parenthesized!(content in input);
                    let fields = pairs(&content, &["config", "default", "env"])?;
                    let default = field(&fields, "default", name.span())?;
                    if !(default.value().starts_with("http://") || default.value().starts_with("https://")) {
                        return Err(Error::new(
                            default.span(),
                            "the default endpoint is an http:// or https:// URL",
                        ));
                    }
                    let env_name = fields.iter().find(|(key, _)| key == "env").map(|(_, value)| value);
                    if let Some(env_name) = env_name {
                        env(env_name)?;
                    }
                    endpoint = Some(Endpoint {
                        config: field(&fields, "config", name.span())?.value(),
                        default: default.value(),
                        env: env_name.map(LitStr::value),
                    });
                }
                "config" => {
                    let content;
                    parenthesized!(content in input);
                    config = literals(&content)?;
                }
                _ => {
                    input.parse::<Token![=]>()?;
                    match name.to_string().as_str() {
                        "id" => id = Some(input.parse::<LitStr>()?),
                        "label" => label = Some(input.parse::<LitStr>()?),
                        "model" => model = Some(input.parse::<LitStr>()?),
                        "models" => {
                            let content;
                            bracketed!(content in input);
                            models = Some(strings(&content)?.iter().map(LitStr::value).collect::<Vec<_>>());
                        }
                        "http" => {
                            let content;
                            bracketed!(content in input);
                            for grant in strings(&content)? {
                                http_grants.push(http(&grant)?);
                            }
                        }
                        _ => {
                            return Err(Error::new(
                                name.span(),
                                "expected `id`, `label`, `model`, `models`, `key(…)`, `endpoint(…)`, `http` or `config(…)`",
                            ));
                        }
                    }
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        let required = |value: Option<LitStr>, what: &str| {
            value.ok_or_else(|| Error::new(span, format!("a setup preset needs `{what} = \"…\"`")))
        };
        let id = required(id, "id")?;
        if !is_name(&id.value()) {
            return Err(Error::new(
                id.span(),
                "a preset id is lowercase letters, digits and `-`, as in \"anthropic\"",
            ));
        }
        let models = models.unwrap_or_default();
        if models.is_empty() {
            return Err(Error::new(
                span,
                "a setup preset needs `models = [\"…\"]`, the models to offer, recommended first",
            ));
        }
        Ok(Self {
            id: id.value(),
            label: required(label, "label")?.value(),
            model: required(model, "model")?.value(),
            models,
            key,
            endpoint,
            http: http_grants,
            config,
        })
    }
}

/// `name = "…"` pairs, each of `allowed`.
fn pairs(input: ParseStream, allowed: &[&str]) -> syn::Result<Vec<(String, LitStr)>> {
    let mut fields = Vec::new();
    while !input.is_empty() {
        let name: Ident = input.parse()?;
        if !allowed.contains(&name.to_string().as_str()) {
            let expected: Vec<String> = allowed.iter().map(|name| format!("`{name}`")).collect();
            return Err(Error::new(name.span(), format!("expected {}", expected.join(" or "))));
        }
        input.parse::<Token![=]>()?;
        fields.push((name.to_string(), input.parse()?));
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(fields)
}

fn field(fields: &[(String, LitStr)], name: &str, span: Span) -> syn::Result<LitStr> {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| Error::new(span, format!("expected `{name} = \"…\"`")))
}

/// `key = value` pairs whose values are string, number or boolean literals,
/// or bracketed lists of them, as JSON.
fn literals(input: ParseStream) -> syn::Result<Vec<(String, String)>> {
    let mut config = Vec::new();
    while !input.is_empty() {
        let key = key(input)?;
        input.parse::<Token![=]>()?;
        let value = if input.peek(syn::token::Bracket) {
            let content;
            bracketed!(content in input);
            let items = Punctuated::<Lit, Token![,]>::parse_terminated(&content)?;
            let items = items.iter().map(literal).collect::<syn::Result<Vec<_>>>()?;
            format!("[{}]", items.join(","))
        } else {
            literal(&input.parse()?)?
        };
        config.push((key, value));
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(config)
}

fn literal(lit: &Lit) -> syn::Result<String> {
    match lit {
        Lit::Str(text) => Ok(quote_json(&text.value())),
        Lit::Int(number) => Ok(number.base10_digits().to_string()),
        Lit::Float(number) => Ok(number.base10_digits().to_string()),
        Lit::Bool(value) => Ok(value.value.to_string()),
        _ => Err(Error::new(
            lit.span(),
            "a config value is a string, number or boolean, or a list of them",
        )),
    }
}

/// A key: an identifier or a string.
fn key(input: ParseStream) -> syn::Result<String> {
    if input.peek(LitStr) {
        Ok(input.parse::<LitStr>()?.value())
    } else {
        let name: Ident = input.parse()?;
        let name = name.to_string();
        Ok(name.strip_prefix("r#").unwrap_or(&name).to_string())
    }
}

/// `name = "summary"` pairs: the slash commands, named without the `/`.
fn commands(input: ParseStream) -> syn::Result<Vec<(String, String)>> {
    let mut commands: Vec<(String, String)> = Vec::new();
    while !input.is_empty() {
        let span = input.span();
        let name = key(input)?;
        if !is_name(&name) || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Err(Error::new(
                span,
                "a command is named with lowercase letters, digits and `-`, without the `/`, as in `help`",
            ));
        }
        if commands.iter().any(|(known, _)| *known == name) {
            return Err(Error::new(span, format!("the command `{name}` is given twice")));
        }
        input.parse::<Token![=]>()?;
        let summary: LitStr = input.parse()?;
        if summary.value().trim().is_empty() || summary.value().contains('\n') {
            return Err(Error::new(summary.span(), "a command's summary is one line"));
        }
        commands.push((name, summary.value()));
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
        }
    }
    Ok(commands)
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Setup {
    fn json(&self) -> String {
        let list = |items: &[String]| {
            let items: Vec<String> = items.iter().map(|item| quote_json(item)).collect();
            format!("[{}]", items.join(","))
        };
        let mut json = format!(
            "{{\"id\":{},\"label\":{},\"model\":{},\"models\":{}",
            quote_json(&self.id),
            quote_json(&self.label),
            quote_json(&self.model),
            list(&self.models)
        );
        if let Some((env, config)) = &self.key {
            json.push_str(&format!(
                ",\"key\":{{\"env\":{},\"config\":{}}}",
                quote_json(env),
                quote_json(config)
            ));
        }
        if let Some(endpoint) = &self.endpoint {
            let env = endpoint
                .env
                .as_deref()
                .map(|env| format!(",\"env\":{}", quote_json(env)))
                .unwrap_or_default();
            json.push_str(&format!(
                ",\"endpoint\":{{\"config\":{},\"default\":{}{env}}}",
                quote_json(&endpoint.config),
                quote_json(&endpoint.default)
            ));
        }
        if !self.http.is_empty() {
            json.push_str(&format!(",\"http\":{}", list(&self.http)));
        }
        if !self.config.is_empty() {
            let pairs: Vec<String> = self
                .config
                .iter()
                .map(|(key, value)| format!("{}:{value}", quote_json(key)))
                .collect();
            json.push_str(&format!(",\"config\":{{{}}}", pairs.join(",")));
        }
        json.push('}');
        json
    }
}

impl Args {
    /// `{"aw":1,…}`, as `docs/06-wit-interfaces.md` defines the `aw:metadata` section: format
    /// version 1, then `requires`, `permissions`, `setup`, `commands` and
    /// `outermost`, each only when given. `kind` is the hook's kind, as
    /// manifests write it.
    pub(crate) fn json(&self, kind: &str) -> Option<String> {
        if self.permissions.is_none() && self.setup.is_empty() && self.commands.is_none() && self.outermost.is_none() {
            return None;
        }
        let mut json = String::from("{\"aw\":1");
        if let Some(permissions) = &self.permissions {
            let requires = permissions.requires();
            if !requires.is_empty() {
                let items: Vec<String> = requires.iter().map(|item| quote_json(item)).collect();
                json.push_str(&format!(",\"requires\":[{}]", items.join(",")));
            }
            json.push_str(&format!(",\"permissions\":{}", permissions.json()));
        }
        if !self.setup.is_empty() {
            let presets: Vec<String> = self.setup.iter().map(Setup::json).collect();
            json.push_str(&format!(",\"setup\":[{}]", presets.join(",")));
        }
        if let Some((_, commands)) = &self.commands {
            let commands: Vec<String> = commands
                .iter()
                .map(|(name, summary)| format!("{{\"name\":{},\"summary\":{}}}", quote_json(name), quote_json(summary)))
                .collect();
            json.push_str(&format!(",\"commands\":[{}]", commands.join(",")));
        }
        if self.outermost.is_some() {
            json.push_str(&format!(",\"outermost\":[{}]", quote_json(kind)));
        }
        json.push('}');
        Some(json)
    }

    /// The custom section holding the metadata of a hook of `kind`, if there
    /// is any. It is only emitted for WebAssembly, where custom sections are
    /// what the host reads.
    pub(crate) fn metadata(&self, kind: &str) -> TokenStream2 {
        self.json(kind).map(section).unwrap_or_default()
    }

    /// Every model the setup presets name, first seen first.
    pub(crate) fn preset_models(&self) -> Vec<String> {
        let mut models: Vec<String> = Vec::new();
        for model in self.setup.iter().flat_map(|setup| &setup.models) {
            if !models.contains(model) {
                models.push(model.clone());
            }
        }
        models
    }
}

/// The `aw:metadata` custom section holding `json`. It is only emitted for
/// WebAssembly, where custom sections are what the host reads; the host
/// reads every chunk the linker puts in the section, one JSON object each.
pub(crate) fn section(json: String) -> TokenStream2 {
    let bytes = syn::LitByteStr::new(json.as_bytes(), Span::call_site());
    let len = json.len();
    quote! {
        #[cfg(target_family = "wasm")]
        const _: () = {
            // SAFETY: the section holds plain bytes that nothing reads at
            // run time; the host reads them from the file. Placing data in
            // a named section is `unsafe` only because a section name
            // could collide with one the linker gives meaning to, and
            // `aw:metadata` is not such a name. Rejected alternative: a
            // file beside the component, which `aw add` and registries
            // would have to carry along with it.
            #[allow(unsafe_code)]
            #[unsafe(link_section = "aw:metadata")]
            #[used]
            static METADATA: [u8; #len] = *#bytes;
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(tokens: TokenStream2) -> Result<Args, String> {
        syn::parse2(tokens).map_err(|error| error.to_string())
    }

    #[test]
    fn requests_become_json() {
        let args = parse(quote! {
            permissions(
                http = ["API.example.com:443"],
                env = ["LANG"],
                fs = [{ mode = "rw" }, { guest = "/docs" }],
                process = ["git", "/usr/bin/env"],
                conversation = "write",
                status = 2,
                terminal,
                requires = [">=0.2", "<0.9"],
            )
        })
        .unwrap();
        assert_eq!(
            args.json("model").unwrap(),
            r#"{"aw":1,"requires":[">=0.2","<0.9"],"permissions":{"http":["api.example.com:443"],"env":["LANG"],"fs":[{"mode":"rw"},{"guest":"/docs","mode":"ro"}],"process":["git","/usr/bin/env"],"conversation":"write","status":2,"terminal":true}}"#
        );
        let spelled = parse(quote! { permissions(terminal = true) }).unwrap();
        assert!(spelled.json("model").unwrap().ends_with(r#""terminal":true}}"#));
        let manifest = parse(quote! { permissions(manifest) }).unwrap();
        assert!(manifest.json("model").unwrap().ends_with(r#""manifest":true}}"#));
        let suggest = parse(quote! { permissions(terminal, suggest) }).unwrap();
        assert!(
            suggest
                .json("model")
                .unwrap()
                .ends_with(r#""terminal":true,"suggest":true}}"#)
        );
        let stdio = parse(quote! { permissions(stdio) }).unwrap();
        assert!(stdio.json("model").unwrap().ends_with(r#""stdio":true}}"#));
        let off = parse(quote! { permissions(terminal = false, http = []) }).unwrap();
        assert!(!off.json("model").unwrap().contains("terminal"));
        assert!(parse(TokenStream2::new()).unwrap().metadata("model").is_empty());
    }

    #[test]
    fn setup_presets_become_json() {
        let args = parse(quote! {
            setup(
                id = "local",
                label = "Local server",
                model = "model",
                models = ["small", "large"],
                endpoint(config = "base_url", default = "http://localhost:8080/v1", env = "LOCAL_HOST"),
                config(max_tokens = 4096, stream = true, stop = ["a", "b"], "top-p" = 0.5),
            ),
            setup(
                id = "cloud",
                label = "Cloud",
                model = "model",
                models = ["large"],
                key(env = "CLOUD_KEY", config = "api_key"),
                http = ["api.cloud.example:443"],
            ),
        })
        .unwrap();
        assert_eq!(
            args.json("model").unwrap(),
            concat!(
                r#"{"aw":1,"setup":["#,
                r#"{"id":"local","label":"Local server","model":"model","models":["small","large"],"#,
                r#""endpoint":{"config":"base_url","default":"http://localhost:8080/v1","env":"LOCAL_HOST"},"#,
                r#""config":{"max_tokens":4096,"stream":true,"stop":["a","b"],"top-p":0.5}},"#,
                r#"{"id":"cloud","label":"Cloud","model":"model","models":["large"],"#,
                r#""key":{"env":"CLOUD_KEY","config":"api_key"},"http":["api.cloud.example:443"]}]}"#
            )
        );
        assert_eq!(args.preset_models(), ["small", "large"]);
    }

    #[test]
    fn commands_become_json() {
        let args = parse(quote! { commands(help = "List the commands", "clear-all" = "Start over") }).unwrap();
        assert_eq!(
            args.json("model").unwrap(),
            r#"{"aw":1,"commands":[{"name":"help","summary":"List the commands"},{"name":"clear-all","summary":"Start over"}]}"#
        );
    }

    #[test]
    fn outermost_names_the_hooks_kind() {
        let args = parse(quote! { outermost }).unwrap();
        assert_eq!(args.json("tools").unwrap(), r#"{"aw":1,"outermost":["tools"]}"#);
        assert!(!args.metadata("tools").is_empty());
        let both = parse(quote! { permissions(env = ["LANG"]), outermost, }).unwrap();
        assert_eq!(
            both.json("model").unwrap(),
            r#"{"aw":1,"permissions":{"http":[],"env":["LANG"],"fs":[],"process":[]},"outermost":["model"]}"#
        );
    }

    #[test]
    fn bad_arguments_are_explained() {
        for (tokens, message) in [
            (
                quote! { perms(http = []) },
                "expected `permissions(…)`, `setup(…)`, `commands(…)` or `outermost`",
            ),
            (quote! { outermost, outermost }, "`outermost` is given twice"),
            (quote! { outermost(model) }, "expected `,`"),
            (quote! { permissions(http = ["example.com"]) }, "`host:port`"),
            (quote! { permissions(env = ["1X"]) }, "environment variable"),
            (quote! { permissions(fs = [{ guest = "work" }]) }, "absolute"),
            (
                quote! { permissions(fs = [{ guest = "/w", mode = "rwx" }]) },
                "\"ro\" or \"rw\"",
            ),
            (
                quote! { permissions(fs = [{ host = "/" }]) },
                "expected `guest` or `mode`",
            ),
            (quote! { permissions(process = ["sh -c"]) }, "program name"),
            (quote! { permissions(process = ["./bin/x"]) }, "program name"),
            (
                quote! { permissions(net = ["x"]) },
                "expected `http`, `schemes`, `env`, `fs`, `process`, `conversation`, `status`, `terminal`, `manifest`, `suggest`, `stdio` or `requires`",
            ),
            (quote! { permissions(terminal = "yes") }, "expected boolean literal"),
            (quote! { permissions(requires = ["soon"]) }, "version requirement"),
            (quote! { permissions(requires = ">=0.2") }, "expected square brackets"),
            (quote! { permissions(status = 0) }, "1 to 8"),
            (quote! { permissions(status = 9) }, "1 to 8"),
            (quote! { permissions(status = "2") }, "expected integer literal"),
            (quote! { permissions(conversation = "all") }, "\"read\" or \"write\""),
            (quote! { permissions(), permissions() }, "given twice"),
            (
                quote! { setup(label = "X", model = "model", models = ["m"]) },
                "needs `id",
            ),
            (
                quote! { setup(id = "x", label = "X", model = "model") },
                "needs `models",
            ),
            (
                quote! { setup(id = "X", label = "X", model = "model", models = ["m"]) },
                "preset id",
            ),
            (
                quote! { setup(id = "x", label = "X", model = "model", models = ["m"], key(env = "1")) },
                "environment variable",
            ),
            (
                quote! { setup(id = "x", label = "X", model = "model", models = ["m"], endpoint(config = "u", default = "localhost")) },
                "http:// or https://",
            ),
            (
                quote! { setup(id = "x", label = "X", model = "model", models = ["m"], config(nested = { a = 1 })) },
                "expected literal",
            ),
            (
                quote! { setup(id = "x", label = "X", model = "model", models = ["m"], region = "eu") },
                "expected `id`, `label`",
            ),
            (
                quote! { setup(id = "x", label = "X", model = "model", models = ["m"]), setup(id = "x", label = "Y", model = "model", models = ["m"]) },
                "given twice",
            ),
            (quote! { commands("/help" = "Help") }, "without the `/`"),
            (quote! { commands(help = "a\nb") }, "one line"),
            (quote! { commands(help = "a", help = "b") }, "given twice"),
        ] {
            let error = parse(tokens).err().unwrap_or_default();
            assert!(error.contains(message), "{message}: {error}");
        }
    }
}
