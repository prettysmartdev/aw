//! `permissions(…)`: the capabilities a hook asks for, embedded in the
//! component's `aw:metadata` custom section.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Error, Ident, LitStr, Token, braced, bracketed, parenthesized};

/// The arguments of `#[aw::hook]` and `#[aw::tools]`: nothing, or
/// `permissions(…)`.
#[derive(Default)]
pub(crate) struct Args {
    permissions: Option<Permissions>,
}

#[derive(Default)]
struct Permissions {
    http: Vec<String>,
    env: Vec<String>,
    fs: Vec<FsRequest>,
    process: Vec<String>,
    conversation: Option<String>,
    status: Option<u8>,
    terminal: bool,
    requires: Vec<String>,
}

/// The most status lines a hook may ask for, as the host grants them.
const MAX_STATUS_LINES: u8 = 8;

struct FsRequest {
    guest: String,
    mode: String,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self::default());
        }
        let key: Ident = input.parse()?;
        if key != "permissions" {
            return Err(Error::new(
                key.span(),
                "expected `permissions(…)`, as in `permissions(http = [\"api.example.com:443\"])`",
            ));
        }
        let content;
        parenthesized!(content in input);
        let permissions = content.parse()?;
        if !input.is_empty() {
            return Err(input.error("expected nothing after `permissions(…)`"));
        }
        Ok(Self {
            permissions: Some(permissions),
        })
    }
}

impl Parse for Permissions {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut permissions = Permissions::default();
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            if key == "terminal" {
                // `terminal` alone, or `terminal = true` as the manifest
                // writes it.
                permissions.terminal = if input.peek(Token![=]) {
                    input.parse::<Token![=]>()?;
                    input.parse::<syn::LitBool>()?.value
                } else {
                    true
                };
                if !input.is_empty() {
                    input.parse::<Token![,]>()?;
                }
                continue;
            }
            input.parse::<Token![=]>()?;
            if key == "conversation" {
                let access: LitStr = input.parse()?;
                if !matches!(access.value().as_str(), "read" | "write") {
                    return Err(Error::new(
                        access.span(),
                        "the conversation access is \"read\" or \"write\"",
                    ));
                }
                permissions.conversation = Some(access.value());
                if !input.is_empty() {
                    input.parse::<Token![,]>()?;
                }
                continue;
            }
            if key == "status" {
                let lines: syn::LitInt = input.parse()?;
                match lines.base10_parse::<u8>() {
                    Ok(count @ 1..=MAX_STATUS_LINES) => permissions.status = Some(count),
                    _ => {
                        return Err(Error::new(
                            lines.span(),
                            "status is the most status lines the hook shows, 1 to 8",
                        ));
                    }
                }
                if !input.is_empty() {
                    input.parse::<Token![,]>()?;
                }
                continue;
            }
            let content;
            bracketed!(content in input);
            match key.to_string().as_str() {
                "http" => {
                    for grant in strings(&content)? {
                        permissions.http.push(http(&grant)?);
                    }
                }
                "env" => {
                    for name in strings(&content)? {
                        permissions.env.push(env(&name)?);
                    }
                }
                "fs" => {
                    let requests = Punctuated::<FsRequest, Token![,]>::parse_terminated(&content)?;
                    permissions.fs.extend(requests);
                }
                "process" => {
                    for program in strings(&content)? {
                        permissions.process.push(program_name(&program)?);
                    }
                }
                "requires" => {
                    for requirement in strings(&content)? {
                        permissions.requires.push(requires(&requirement)?);
                    }
                }
                _ => {
                    return Err(Error::new(
                        key.span(),
                        "expected `http`, `env`, `fs`, `process`, `conversation`, `status`, `terminal` or `requires`",
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(permissions)
    }
}

impl Parse for FsRequest {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let content;
        let braces = braced!(content in input);
        let mut guest = None;
        let mut mode = None;
        while !content.is_empty() {
            let key: Ident = content.parse()?;
            content.parse::<Token![=]>()?;
            let value: LitStr = content.parse()?;
            match key.to_string().as_str() {
                "guest" if value.value().starts_with('/') => guest = Some(value.value()),
                "guest" => {
                    return Err(Error::new(
                        value.span(),
                        "the guest path must be absolute, as in \"/work\"",
                    ));
                }
                "mode" if matches!(value.value().as_str(), "ro" | "rw") => mode = Some(value.value()),
                "mode" => return Err(Error::new(value.span(), "the mode is \"ro\" or \"rw\"")),
                _ => return Err(Error::new(key.span(), "expected `guest` or `mode`")),
            }
            if !content.is_empty() {
                content.parse::<Token![,]>()?;
            }
        }
        let guest = guest.ok_or_else(|| Error::new(braces.span.join(), "an fs request needs `guest = \"/path\"`"))?;
        Ok(Self {
            guest,
            mode: mode.unwrap_or_else(|| "ro".to_string()),
        })
    }
}

/// The string literals of a bracketed list.
fn strings(input: ParseStream) -> syn::Result<Vec<LitStr>> {
    Ok(Punctuated::<LitStr, Token![,]>::parse_terminated(input)?
        .into_iter()
        .collect())
}

/// Checks a `host:port` request.
fn http(grant: &LitStr) -> syn::Result<String> {
    let value = grant.value();
    let valid = value.rsplit_once(':').is_some_and(|(host, port)| {
        port.parse::<u16>().is_ok()
            && !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'))
    });
    if valid {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(Error::new(
            grant.span(),
            "an http request is `host:port`, as in \"api.example.com:443\"",
        ))
    }
}

/// Checks an environment variable name.
fn env(name: &LitStr) -> syn::Result<String> {
    let value = name.value();
    let valid = value
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(value)
    } else {
        Err(Error::new(name.span(), "not an environment variable name"))
    }
}

/// Checks an aw version requirement, such as `>=0.2` or `>=0.2, <0.4`: the
/// host parses it, so this only refuses what cannot be one.
fn requires(requirement: &LitStr) -> syn::Result<String> {
    let value = requirement.value();
    let valid = value.chars().any(|c| c.is_ascii_digit())
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | ',' | ' ' | '<' | '>' | '=' | '^' | '~' | '*' | '-' | '+')
        });
    if valid {
        Ok(value)
    } else {
        Err(Error::new(
            requirement.span(),
            "a requirement is a version requirement on aw, as in \">=0.2\"",
        ))
    }
}

/// Checks a program request: a name looked up on `PATH`, or an absolute
/// path, as the manifest's `process` grant takes it.
fn program_name(program: &LitStr) -> syn::Result<String> {
    let value = program.value();
    let parts_ok = if let Some(path) = value.strip_prefix('/') {
        path.split('/').all(|part| !matches!(part, "" | "." | ".."))
    } else {
        !value.is_empty() && !value.contains('/') && value != "." && value != ".."
    };
    if parts_ok && !value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Ok(value)
    } else {
        Err(Error::new(
            program.span(),
            "a process request is a program name, as in \"git\", or an absolute path",
        ))
    }
}

impl Args {
    /// The custom section holding the requested permissions, if any were
    /// given. It is only emitted for WebAssembly, where custom sections are
    /// what the host reads.
    pub(crate) fn metadata(&self) -> TokenStream2 {
        let Some(permissions) = &self.permissions else {
            return TokenStream2::new();
        };
        let json = permissions.json();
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
}

impl Permissions {
    /// `{"aw":1,"permissions":{…}}`, as `wit.md` defines the `aw:metadata`
    /// section: format version 1, and the requested permissions.
    fn json(&self) -> String {
        let list = |items: &[String]| {
            let items: Vec<String> = items.iter().map(|item| quote_json(item)).collect();
            format!("[{}]", items.join(","))
        };
        let fs: Vec<String> = self
            .fs
            .iter()
            .map(|request| {
                format!(
                    "{{\"guest\":{},\"mode\":{}}}",
                    quote_json(&request.guest),
                    quote_json(&request.mode)
                )
            })
            .collect();
        let conversation = self
            .conversation
            .as_deref()
            .map(|access| format!(",\"conversation\":{}", quote_json(access)))
            .unwrap_or_default();
        let status = self
            .status
            .map(|lines| format!(",\"status\":{lines}"))
            .unwrap_or_default();
        let terminal = if self.terminal { ",\"terminal\":true" } else { "" };
        let requires = if self.requires.is_empty() {
            String::new()
        } else {
            format!(",\"requires\":{}", list(&self.requires))
        };
        format!(
            "{{\"aw\":1{requires},\"permissions\":{{\"http\":{},\"env\":{},\"fs\":[{}],\"process\":{}{conversation}{status}{terminal}}}}}",
            list(&self.http),
            list(&self.env),
            fs.join(","),
            list(&self.process)
        )
    }
}

/// `text` as a JSON string.
fn quote_json(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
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
                fs = [{ guest = "/work", mode = "rw" }, { guest = "/docs" }],
                process = ["git", "/usr/bin/env"],
                conversation = "write",
                status = 2,
                terminal,
                requires = [">=0.2", "<0.9"],
            )
        })
        .unwrap();
        assert_eq!(
            args.permissions.unwrap().json(),
            r#"{"aw":1,"requires":[">=0.2","<0.9"],"permissions":{"http":["api.example.com:443"],"env":["LANG"],"fs":[{"guest":"/work","mode":"rw"},{"guest":"/docs","mode":"ro"}],"process":["git","/usr/bin/env"],"conversation":"write","status":2,"terminal":true}}"#
        );
        let spelled = parse(quote! { permissions(terminal = true) }).unwrap();
        assert!(spelled.permissions.unwrap().json().ends_with(r#""terminal":true}}"#));
        let off = parse(quote! { permissions(terminal = false, http = []) }).unwrap();
        assert!(!off.permissions.unwrap().json().contains("terminal"));
        assert!(parse(TokenStream2::new()).unwrap().metadata().is_empty());
    }

    #[test]
    fn bad_requests_are_explained() {
        for (tokens, message) in [
            (quote! { perms(http = []) }, "expected `permissions(…)`"),
            (quote! { permissions(http = ["example.com"]) }, "`host:port`"),
            (quote! { permissions(env = ["1X"]) }, "environment variable"),
            (quote! { permissions(fs = [{ guest = "work" }]) }, "absolute"),
            (
                quote! { permissions(fs = [{ guest = "/w", mode = "rwx" }]) },
                "\"ro\" or \"rw\"",
            ),
            (quote! { permissions(fs = [{ mode = "rw" }]) }, "needs `guest"),
            (quote! { permissions(process = ["sh -c"]) }, "program name"),
            (quote! { permissions(process = ["./bin/x"]) }, "program name"),
            (
                quote! { permissions(net = ["x"]) },
                "expected `http`, `env`, `fs`, `process`, `conversation`, `status`, `terminal` or `requires`",
            ),
            (quote! { permissions(terminal = "yes") }, "expected boolean literal"),
            (quote! { permissions(requires = ["soon"]) }, "version requirement"),
            (quote! { permissions(requires = ">=0.2") }, "expected square brackets"),
            (quote! { permissions(status = 0) }, "1 to 8"),
            (quote! { permissions(status = 9) }, "1 to 8"),
            (quote! { permissions(status = "2") }, "expected integer literal"),
            (quote! { permissions(conversation = "all") }, "\"read\" or \"write\""),
        ] {
            let error = parse(tokens).err().unwrap_or_default();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(quote_json("a\"b\\c\n"), r#""a\"b\\c\u000a""#);
    }
}
