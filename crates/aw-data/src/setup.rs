//! What a component declares in its `aw:metadata` beyond its permissions:
//! the model setup presets `aw init` and `aw add` configure a model hook
//! with, and the slash commands an input hook dispatches.

use std::fmt;

use serde::Deserialize;

use crate::env::ProcessEnv;
use crate::manifest::{HttpGrant, validate_env_name, validate_name};
use crate::metadata::{MetadataError, PermissionRequest};

/// One way to set up a model hook: a provider, or a local server, with the
/// config keys the component reads its model, key and endpoint from.
///
/// It configures and offers grants; it grants nothing by itself. `aw init`
/// and `aw add` show the user the grants it implies, and only the manifest
/// they write grants them.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelSetup {
    /// A short name, unique in the component, such as `anthropic`.
    pub id: String,
    /// What the user picks, such as `Anthropic`.
    pub label: String,
    /// The config key the model id is written to.
    pub model: String,
    /// The models to offer when the component cannot list them, the
    /// recommended one first.
    pub models: Vec<String>,
    /// The API key, when the provider needs one.
    pub key: Option<SetupKey>,
    /// Where the provider is, when the user may move it.
    pub endpoint: Option<SetupEndpoint>,
    /// The `host:port` pairs the hook needs, besides its endpoint's.
    pub http: Vec<HttpGrant>,
    /// Literal config to write as it is: strings, numbers, booleans and
    /// lists of them, never a table, so a preset can never name a secret.
    pub config: toml::Table,
}

/// Where a model's API key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupKey {
    /// The variable holding the key, such as `ANTHROPIC_API_KEY`.
    pub env: String,
    /// The config key the hook reads it from, written as
    /// `{ env = "<var>" }` so the host resolves the secret.
    pub config: String,
}

/// A model's endpoint, which a variable may move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupEndpoint {
    /// The config key the URL is written to.
    pub config: String,
    /// The URL when the variable is not set.
    pub default: String,
    /// The variable that moves it: a URL or `host[:port]`, whose scheme,
    /// host and port replace the default's.
    pub env: Option<String>,
}

/// A slash command an input hook dispatches, as its metadata declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDecl {
    /// The name without the `/`, such as `help`.
    pub name: String,
    /// One line saying what it does.
    pub summary: String,
}

/// Where a model's endpoint is, once its variable is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The URL written to the hook's config.
    pub url: String,
    /// The `host:port` the hook is granted.
    pub authority: HttpGrant,
    /// The variable that moved it, when one did.
    pub moved_by: Option<String>,
}

/// An endpoint variable that is not a URL or `host[:port]`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{var} is `{value}`, which is not a URL or host:port")]
pub struct InvalidEndpoint {
    /// The variable.
    pub var: String,
    /// Its value.
    pub value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawSetup {
    id: String,
    label: String,
    model: String,
    models: Vec<String>,
    #[serde(default)]
    key: Option<RawKey>,
    #[serde(default)]
    endpoint: Option<RawEndpoint>,
    #[serde(default)]
    http: Vec<String>,
    #[serde(default)]
    config: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    env: String,
    config: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEndpoint {
    config: String,
    default: String,
    #[serde(default)]
    env: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawCommand {
    name: String,
    summary: String,
}

/// The most characters a label, summary or model id may have.
const MAX_TEXT: usize = 200;

/// Checks one line of text shown to the user: not empty, no control
/// characters, at most [`MAX_TEXT`] characters.
pub(crate) fn line(text: &str, what: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        Err(format!("{what} is empty"))
    } else if text.chars().any(char::is_control) {
        Err(format!("{what} `{}` has control characters", text.escape_debug()))
    } else if text.chars().count() > MAX_TEXT {
        Err(format!("{what} is longer than {MAX_TEXT} characters"))
    } else {
        Ok(())
    }
}

/// Checks a config key a preset writes.
fn config_key(key: &str) -> Result<(), String> {
    validate_name(key).map_err(|_| format!("`{key}` is not a config key: use lowercase letters, digits, `-` and `_`"))
}

impl RawSetup {
    pub(crate) fn validate(self) -> Result<ModelSetup, MetadataError> {
        let id = self.id.clone();
        let invalid = |reason: String| MetadataError::InvalidSetup {
            preset: id.clone(),
            reason,
        };
        validate_name(&self.id)
            .map_err(|_| invalid("its id must be lowercase letters, digits, `-` and `_`".to_string()))?;
        line(&self.label, "its label").map_err(invalid)?;
        config_key(&self.model).map_err(invalid)?;
        if self.models.is_empty() {
            return Err(invalid("it lists no models".to_string()));
        }
        for model in &self.models {
            line(model, "a model id").map_err(invalid)?;
        }
        let mut keys = vec![self.model.clone()];
        let key = match self.key {
            Some(key) => {
                validate_env_name(&key.env).map_err(invalid)?;
                config_key(&key.config).map_err(invalid)?;
                keys.push(key.config.clone());
                Some(SetupKey {
                    env: key.env,
                    config: key.config,
                })
            }
            None => None,
        };
        let endpoint = match self.endpoint {
            Some(endpoint) => {
                config_key(&endpoint.config).map_err(invalid)?;
                Url::parse(&endpoint.default).ok_or_else(|| {
                    invalid(format!(
                        "its endpoint `{}` is not an http or https URL",
                        endpoint.default
                    ))
                })?;
                if let Some(var) = &endpoint.env {
                    validate_env_name(var).map_err(invalid)?;
                }
                keys.push(endpoint.config.clone());
                Some(SetupEndpoint {
                    config: endpoint.config,
                    default: endpoint.default,
                    env: endpoint.env,
                })
            }
            None => None,
        };
        let http = self
            .http
            .iter()
            .map(|grant| grant.parse::<HttpGrant>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let mut config = toml::Table::new();
        for (name, value) in self.config {
            config_key(&name).map_err(invalid)?;
            keys.push(name.clone());
            let value = literal(&value).ok_or_else(|| {
                invalid(format!(
                    "config `{name}` is not a string, number, boolean or list of them"
                ))
            })?;
            config.insert(name, value);
        }
        let mut seen = std::collections::BTreeSet::new();
        if let Some(twice) = keys.iter().find(|key| !seen.insert(key.as_str())) {
            return Err(invalid(format!("it writes config `{twice}` twice")));
        }
        Ok(ModelSetup {
            id: self.id,
            label: self.label,
            model: self.model,
            models: self.models,
            key,
            endpoint,
            http,
            config,
        })
    }
}

/// `value` as a literal TOML value: never a table, which could be a
/// secret reference.
fn literal(value: &serde_json::Value) -> Option<toml::Value> {
    use serde_json::Value;
    match value {
        Value::String(text) => Some(toml::Value::String(text.clone())),
        Value::Bool(flag) => Some(toml::Value::Boolean(*flag)),
        Value::Number(number) => number
            .as_i64()
            .map(toml::Value::Integer)
            .or_else(|| number.as_f64().map(toml::Value::Float)),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Array(_) | Value::Object(_) => None,
                item => literal(item),
            })
            .collect::<Option<Vec<_>>>()
            .map(toml::Value::Array),
        Value::Null | Value::Object(_) => None,
    }
}

impl RawCommand {
    pub(crate) fn validate(self) -> Result<CommandDecl, MetadataError> {
        let invalid = |reason: String| MetadataError::InvalidCommand {
            name: self.name.clone(),
            reason,
        };
        let starts_with_letter = self.name.starts_with(|c: char| c.is_ascii_lowercase());
        if !starts_with_letter || validate_name(&self.name).is_err() {
            return Err(invalid(
                "a command name is lowercase letters, digits, `-` and `_`, starting with a letter, without the `/`"
                    .to_string(),
            ));
        }
        line(&self.summary, "its summary").map_err(invalid)?;
        Ok(CommandDecl {
            name: self.name,
            summary: self.summary,
        })
    }
}

impl ModelSetup {
    /// Whether the variable the API key comes from is set; always for a
    /// provider that needs no key.
    pub fn key_found(&self, env: &ProcessEnv) -> bool {
        self.key.as_ref().is_none_or(|key| env.var(&key.env).is_some())
    }

    /// Where the endpoint is in `env`: the default, moved by the
    /// endpoint's variable when it is set. `None` when the preset has no
    /// endpoint.
    pub fn endpoint(&self, env: &ProcessEnv) -> Result<Option<Endpoint>, InvalidEndpoint> {
        let Some(endpoint) = &self.endpoint else {
            return Ok(None);
        };
        // The default was checked when the metadata was read.
        let Some(default) = Url::parse(&endpoint.default) else {
            return Ok(None);
        };
        let moved = endpoint
            .env
            .as_deref()
            .and_then(|var| env.var(var).map(|value| (var, value)));
        let url = match moved {
            Some((var, value)) => default.moved(value).ok_or_else(|| InvalidEndpoint {
                var: var.to_string(),
                value: value.to_string(),
            })?,
            None => default,
        };
        Ok(Some(Endpoint {
            authority: url.authority(),
            url: url.to_string(),
            moved_by: moved.map(|(var, _)| var.to_string()),
        }))
    }

    /// The `http` grants the hook needs in `env`: its endpoint's, then the
    /// preset's own, without duplicates, and `schemes = ["http"]` when the
    /// endpoint is plain HTTP.
    pub fn grants(&self, env: &ProcessEnv) -> Result<Vec<PermissionRequest>, InvalidEndpoint> {
        let endpoint = self.endpoint(env)?;
        let plain = endpoint
            .as_ref()
            .is_some_and(|endpoint| endpoint.url.starts_with("http://"));
        let mut grants: Vec<PermissionRequest> = Vec::new();
        let authority = endpoint.map(|endpoint| endpoint.authority);
        for grant in authority.into_iter().chain(self.http.iter().cloned()) {
            let grant = PermissionRequest::Http(grant);
            if !grants.contains(&grant) {
                grants.push(grant);
            }
        }
        // Every hook has `https`; a plain-HTTP endpoint needs the scheme.
        if plain {
            grants.push(PermissionRequest::Scheme("http".to_string()));
        }
        Ok(grants)
    }

    /// The hook's config for `model` in `env`: the model, the key as a
    /// secret reference, the endpoint and the literal config.
    pub fn config(&self, model: &str, env: &ProcessEnv) -> Result<toml::Table, InvalidEndpoint> {
        let mut config = self.config.clone();
        config.insert(self.model.clone(), model.into());
        if let Some(key) = &self.key {
            let mut secret = toml::Table::new();
            secret.insert("env".into(), key.env.clone().into());
            config.insert(key.config.clone(), toml::Value::Table(secret));
        }
        if let (Some(setup), Some(endpoint)) = (&self.endpoint, self.endpoint(env)?) {
            config.insert(setup.config.clone(), endpoint.url.into());
        }
        Ok(config)
    }
}

/// A URL as setup reads one: `http` or `https`, a host, an optional port
/// and a path.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Url {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
}

impl Url {
    fn parse(text: &str) -> Option<Self> {
        let (scheme, rest) = text.split_once("://")?;
        if !matches!(scheme, "http" | "https") {
            return None;
        }
        let (authority, path) = match rest.find('/') {
            Some(index) => rest.split_at(index),
            None => (rest, ""),
        };
        let (host, port) = split_authority(authority)?;
        Some(Self {
            scheme: scheme.to_string(),
            host,
            port,
            path: path.trim_end_matches('/').to_string(),
        })
    }

    /// This URL moved to `value`, a URL or `host[:port]`: its scheme, host
    /// and port where given, and its path if it has one, else this URL's.
    fn moved(&self, value: &str) -> Option<Self> {
        let (scheme, rest) = match value.split_once("://") {
            Some((scheme, rest)) if matches!(scheme, "http" | "https") => (scheme.to_string(), rest),
            Some(_) => return None,
            None => (self.scheme.clone(), value),
        };
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, path.trim_end_matches('/')),
            None => (rest, ""),
        };
        let (host, port) = split_authority(authority)?;
        Some(Self {
            port: port.or(if scheme == self.scheme { self.port } else { None }),
            scheme,
            host,
            path: if path.is_empty() {
                self.path.clone()
            } else {
                format!("/{path}")
            },
        })
    }

    fn authority(&self) -> HttpGrant {
        let port = self.port.unwrap_or(if self.scheme == "https" { 443 } else { 80 });
        HttpGrant::exact(self.host.clone(), port)
    }
}

/// `host[:port]`, with a valid host.
fn split_authority(authority: &str) -> Option<(String, Option<u16>)> {
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(':') && !port.contains(']') => (host, Some(port.parse().ok()?)),
        _ => (authority, None),
    };
    let valid = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'));
    valid.then(|| (host.to_ascii_lowercase(), port))
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.scheme, self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        f.write_str(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ComponentMetadata;

    fn parse(text: &str) -> Result<ComponentMetadata, MetadataError> {
        ComponentMetadata::parse([text.as_bytes()])
    }

    const OLLAMA: &str = r#"{"setup":[{"id":"ollama","label":"Ollama","model":"model","models":["qwen3:8b"],
        "endpoint":{"config":"base_url","default":"http://localhost:11434/v1","env":"OLLAMA_HOST"},
        "config":{"provider":"ollama"}}]}"#;

    const ANTHROPIC: &str = r#"{"setup":[{"id":"anthropic","label":"Anthropic","model":"model",
        "models":["claude-opus-5-5","claude-haiku-5-5"],"key":{"env":"ANTHROPIC_API_KEY","config":"api_key"},
        "http":["api.anthropic.com:443"]}]}"#;

    #[test]
    fn presets_are_read_and_configure_the_hook() {
        let setup = parse(ANTHROPIC).unwrap().setup.remove(0);
        assert_eq!(setup.id, "anthropic");
        let env = ProcessEnv::new("/");
        assert!(!setup.key_found(&env));
        assert!(setup.key_found(&env.clone().with_var("ANTHROPIC_API_KEY", "k")));
        let config = setup.config("claude-haiku-5-5", &env).unwrap();
        assert_eq!(
            toml::Value::Table(config).to_string(),
            r#"{ api_key = { env = "ANTHROPIC_API_KEY" }, model = "claude-haiku-5-5" }"#
        );
        let grants: Vec<String> = setup.grants(&env).unwrap().iter().map(ToString::to_string).collect();
        assert_eq!(grants, ["http api.anthropic.com:443"]);
    }

    #[test]
    fn a_variable_moves_the_endpoint_and_its_grant() {
        let setup = parse(OLLAMA).unwrap().setup.remove(0);
        assert!(setup.key_found(&ProcessEnv::new("/")), "no key needed");
        let at = |value: Option<&str>| {
            let env = match value {
                Some(value) => ProcessEnv::new("/").with_var("OLLAMA_HOST", value),
                None => ProcessEnv::new("/"),
            };
            setup
                .endpoint(&env)
                .map(|endpoint| endpoint.map(|endpoint| (endpoint.url, endpoint.authority.to_string())))
        };
        let pair = |url: &str, authority: &str| Ok(Some((url.to_string(), authority.to_string())));
        assert_eq!(at(None), pair("http://localhost:11434/v1", "localhost:11434"));
        assert_eq!(at(Some("0.0.0.0")), pair("http://0.0.0.0:11434/v1", "0.0.0.0:11434"));
        assert_eq!(at(Some("http://gpu:9000/")), pair("http://gpu:9000/v1", "gpu:9000"));
        assert_eq!(at(Some("https://gpu")), pair("https://gpu/v1", "gpu:443"));
        assert_eq!(
            at(Some("https://proxy/ollama/v1/")),
            pair("https://proxy/ollama/v1", "proxy:443")
        );
        let schemes = |value: Option<&str>| {
            let env = match value {
                Some(value) => ProcessEnv::new("/").with_var("OLLAMA_HOST", value),
                None => ProcessEnv::new("/"),
            };
            setup
                .grants(&env)
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(schemes(None), ["http localhost:11434", "scheme http"]);
        assert_eq!(schemes(Some("https://gpu")), ["http gpu:443"]);
        let error = at(Some("ftp://x")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "OLLAMA_HOST is `ftp://x`, which is not a URL or host:port"
        );
        let config = setup.config("qwen3:8b", &ProcessEnv::new("/")).unwrap();
        assert_eq!(
            toml::Value::Table(config).to_string(),
            r#"{ base_url = "http://localhost:11434/v1", model = "qwen3:8b", provider = "ollama" }"#
        );
    }

    #[test]
    fn invalid_presets_say_which_and_why() {
        let error = |preset: &str| parse(&format!(r#"{{"setup":[{preset}]}}"#)).unwrap_err().to_string();
        let base = r#""id":"p","label":"P","model":"model","models":["m"]"#;
        assert!(parse(&format!(r#"{{"setup":[{{{base}}}]}}"#)).is_ok());
        for (preset, reason) in [
            (r#"{"id":"P","label":"P","model":"model","models":["m"]}"#, "its id"),
            (
                r#"{"id":"p","label":"","model":"model","models":["m"]}"#,
                "its label is empty",
            ),
            (
                r#"{"id":"p","label":"P","model":"Model","models":["m"]}"#,
                "not a config key",
            ),
            (
                r#"{"id":"p","label":"P","model":"model","models":[]}"#,
                "lists no models",
            ),
            (
                r#"{"id":"p","label":"P","model":"model","models":["a\u001bb"]}"#,
                "control characters",
            ),
            (
                &format!(r#"{{{base},"key":{{"env":"1X","config":"api_key"}}}}"#),
                "environment variable",
            ),
            (
                &format!(r#"{{{base},"endpoint":{{"config":"u","default":"ftp://x"}}}}"#),
                "http or https",
            ),
            (
                &format!(r#"{{{base},"endpoint":{{"config":"u","default":"http://x","env":"A B"}}}}"#),
                "environment variable",
            ),
            (&format!(r#"{{{base},"http":["example.com"]}}"#), "needs a port"),
            (
                &format!(r#"{{{base},"config":{{"model":"x"}}}}"#),
                "config `model` twice",
            ),
            (
                &format!(r#"{{{base},"config":{{"key":{{"env":"SECRET"}}}}}}"#),
                "not a string",
            ),
            (&format!(r#"{{{base},"config":{{"key":null}}}}"#), "not a string"),
            (&format!(r#"{{{base},"extra":1}}"#), "unknown field"),
        ] {
            let message = error(preset);
            assert!(message.contains(reason), "{preset}: {message}");
        }
        assert!(error(r#"{"id":"p","label":"P","model":"model","models":[]}"#).contains("setup preset `p`"));
    }

    #[test]
    fn literal_config_keeps_its_types() {
        let setup = parse(
            r#"{"setup":[{"id":"p","label":"P","model":"model","models":["m"],
            "config":{"a":1,"b":1.5,"c":true,"d":["x",2]}}]}"#,
        )
        .unwrap()
        .setup
        .remove(0);
        assert_eq!(
            toml::Value::Table(setup.config).to_string(),
            r#"{ a = 1, b = 1.5, c = true, d = ["x", 2] }"#
        );
    }

    #[test]
    fn commands_are_named_without_the_slash() {
        let metadata = parse(
            r#"{"commands":[{"name":"help","summary":"list these commands"}]}{"commands":[{"name":"quit","summary":"end the chat"}]}"#,
        )
        .unwrap();
        let names: Vec<&str> = metadata.commands.iter().map(|command| command.name.as_str()).collect();
        assert_eq!(names, ["help", "quit"]);
        let error = |text: &str| parse(text).unwrap_err().to_string();
        assert!(error(r#"{"commands":[{"name":"/help","summary":"x"}]}"#).contains("without the `/`"));
        assert!(error(r#"{"commands":[{"name":"help","summary":""}]}"#).contains("summary is empty"));
        assert!(
            error(r#"{"commands":[{"name":"help","summary":"a"},{"name":"help","summary":"b"}]}"#)
                .contains("declared twice")
        );
    }
}
