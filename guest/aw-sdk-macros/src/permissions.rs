//! `permissions(…)`: the capabilities a hook asks for, embedded in the
//! component's `aw:metadata` custom section.

use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Error, Ident, LitStr, Token, braced, bracketed};

/// `permissions(…)`: what the hook asks the manifest to grant.
#[derive(Default)]
pub(crate) struct Permissions {
    http: Vec<String>,
    schemes: Vec<String>,
    env: Vec<String>,
    fs: Vec<FsRequest>,
    process: Vec<String>,
    conversation: Option<String>,
    status: Option<u8>,
    terminal: bool,
    manifest: bool,
    suggest: bool,
    stdio: bool,
    requires: Vec<String>,
}

/// The most status lines a hook may ask for, as the host grants them.
const MAX_STATUS_LINES: u8 = 8;

struct FsRequest {
    /// Where the hook expects to see the directory; none to see whatever
    /// directory it is granted at its host path.
    guest: Option<String>,
    mode: String,
}

impl Parse for Permissions {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut permissions = Permissions::default();
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            if key == "terminal" || key == "manifest" || key == "suggest" || key == "stdio" {
                // `terminal` alone, or `terminal = true` as the manifest
                // writes it; `manifest`, `suggest` and `stdio` the same.
                let value = if input.peek(Token![=]) {
                    input.parse::<Token![=]>()?;
                    input.parse::<syn::LitBool>()?.value
                } else {
                    true
                };
                if key == "terminal" {
                    permissions.terminal = value;
                } else if key == "manifest" {
                    permissions.manifest = value;
                } else if key == "stdio" {
                    permissions.stdio = value;
                } else {
                    permissions.suggest = value;
                }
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
                "schemes" => {
                    for scheme in strings(&content)? {
                        permissions.schemes.push(self::scheme(&scheme)?);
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
                        "expected `http`, `schemes`, `env`, `fs`, `process`, `conversation`, `status`, `terminal`, `manifest`, `suggest`, `stdio` or `requires`",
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
        braced!(content in input);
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
        Ok(Self {
            guest,
            mode: mode.unwrap_or_else(|| "ro".to_string()),
        })
    }
}

/// The string literals of a bracketed list.
pub(crate) fn strings(input: ParseStream) -> syn::Result<Vec<LitStr>> {
    Ok(Punctuated::<LitStr, Token![,]>::parse_terminated(input)?
        .into_iter()
        .collect())
}

/// Checks a `host:port` request.
pub(crate) fn http(grant: &LitStr) -> syn::Result<String> {
    let value = grant.value().to_ascii_lowercase();
    let valid = value.rsplit_once(':').is_some_and(|(host, port)| {
        let port_ok = port == "*" || port.parse::<u16>().is_ok();
        let host_ok = if host == "*" {
            port != "*"
        } else {
            let name = host.strip_prefix("*.").unwrap_or(host);
            !name.is_empty()
                && (name.contains('.') || !host.starts_with("*."))
                && !name.contains('*')
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'))
        };
        port_ok && host_ok
    });
    if valid {
        Ok(value)
    } else {
        Err(Error::new(
            grant.span(),
            "an http request is `host:port` or a pattern, as in \"api.example.com:443\", \"*.example.com:443\" or \"*:443\"",
        ))
    }
}

/// Checks a URL scheme name: lowercase, without `:`.
fn scheme(scheme: &LitStr) -> syn::Result<String> {
    let value = scheme.value();
    let valid = value.starts_with(|c: char| c.is_ascii_lowercase())
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'));
    if valid {
        Ok(value)
    } else {
        Err(Error::new(
            scheme.span(),
            "a scheme is lowercase, without `:`, as in \"http\"",
        ))
    }
}

/// Checks an environment variable name.
pub(crate) fn env(name: &LitStr) -> syn::Result<String> {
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

impl Permissions {
    /// The aw versions the component needs, for the `requires` key.
    pub(crate) fn requires(&self) -> &[String] {
        &self.requires
    }

    /// The value of the `permissions` key of the `aw:metadata` section.
    pub(crate) fn json(&self) -> String {
        let list = |items: &[String]| {
            let items: Vec<String> = items.iter().map(|item| quote_json(item)).collect();
            format!("[{}]", items.join(","))
        };
        let fs: Vec<String> = self
            .fs
            .iter()
            .map(|request| {
                let guest = request
                    .guest
                    .as_deref()
                    .map(|guest| format!("\"guest\":{},", quote_json(guest)))
                    .unwrap_or_default();
                format!("{{{guest}\"mode\":{}}}", quote_json(&request.mode))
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
        let schemes = if self.schemes.is_empty() {
            String::new()
        } else {
            format!(",\"schemes\":{}", list(&self.schemes))
        };
        let terminal = if self.terminal { ",\"terminal\":true" } else { "" };
        let manifest = if self.manifest { ",\"manifest\":true" } else { "" };
        let suggest = if self.suggest { ",\"suggest\":true" } else { "" };
        let stdio = if self.stdio { ",\"stdio\":true" } else { "" };
        format!(
            "{{\"http\":{}{schemes},\"env\":{},\"fs\":[{}],\"process\":{}{conversation}{status}{terminal}{manifest}{suggest}{stdio}}}",
            list(&self.http),
            list(&self.env),
            fs.join(","),
            list(&self.process)
        )
    }
}

/// `text` as a JSON string.
pub(crate) fn quote_json(text: &str) -> String {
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

    fn lit(text: &str) -> LitStr {
        LitStr::new(text, proc_macro2::Span::call_site())
    }

    #[test]
    fn http_requests_may_be_patterns() {
        for grant in [
            "api.example.com:443",
            "*.example.com:443",
            "*:443",
            "example.com:*",
            "[::1]:80",
        ] {
            assert_eq!(http(&lit(grant)).unwrap(), grant);
        }
        for grant in ["*:*", "ex*.com:443", "*.*.com:443", "*.com:443", "example.com", "a b:1"] {
            assert!(http(&lit(grant)).is_err(), "{grant}");
        }
        assert_eq!(scheme(&lit("http")).unwrap(), "http");
        assert!(scheme(&lit("HTTP")).is_err());
    }

    #[test]
    fn schemes_are_written_only_when_asked_for() {
        let parsed: Permissions = syn::parse_str(r#"http = ["*:443"], schemes = ["http"]"#).unwrap();
        assert_eq!(
            parsed.json(),
            r#"{"http":["*:443"],"schemes":["http"],"env":[],"fs":[],"process":[]}"#
        );
        let parsed: Permissions = syn::parse_str(r#"http = ["a.com:443"]"#).unwrap();
        assert_eq!(parsed.json(), r#"{"http":["a.com:443"],"env":[],"fs":[],"process":[]}"#);
    }

    #[test]
    fn json_strings_are_escaped() {
        assert_eq!(quote_json("a\"b\\c\n"), r#""a\"b\\c\u000a""#);
    }
}
