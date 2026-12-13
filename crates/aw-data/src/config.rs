//! Hook config as passed through `wasi:config`: one string per top-level key,
//! with `{ env = "NAME" }` secrets resolved by the host.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value as Json;

use crate::env::ProcessEnv;
use crate::manifest::{HookConfig, ManifestError};

/// A hook's config, ready for `wasi:config`.
///
/// String values pass through as they are; numbers, booleans, arrays and
/// tables are encoded as JSON. Values that contain a secret never appear in
/// `Debug` output.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedConfig {
    entries: BTreeMap<String, Entry>,
}

#[derive(Clone, PartialEq, Eq)]
struct Entry {
    value: String,
    /// What the manifest wrote, for checking it against the component's
    /// declaration.
    shape: Shape,
    secret: bool,
    /// The variables its `{ env = "NAME" }` references read, in order.
    refs: Vec<String>,
}

impl ResolvedConfig {
    /// Resolves `config` for `hook`, reading secrets from `env`.
    pub fn resolve(config: &HookConfig, hook: &str, env: &ProcessEnv) -> Result<Self, ManifestError> {
        let mut entries = BTreeMap::new();
        for (key, value) in &config.table {
            let mut refs = Vec::new();
            let shape = Shape::of(value);
            let json = to_json(value, env, &mut refs).map_err(|var| ManifestError::MissingSecret {
                hook: hook.to_string(),
                var,
                location: config.location.clone(),
            })?;
            let value = match json {
                Json::String(text) => text,
                other => other.to_string(),
            };
            entries.insert(
                key.clone(),
                Entry {
                    value,
                    shape,
                    secret: !refs.is_empty(),
                    refs,
                },
            );
        }
        Ok(Self { entries })
    }

    /// The value of `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|entry| entry.value.as_str())
    }

    /// Whether `key`'s value holds a secret.
    pub fn is_secret(&self, key: &str) -> bool {
        self.entries.get(key).is_some_and(|entry| entry.secret)
    }

    /// Sets `key` to a literal `value`, as a setting does; a literal is
    /// never a secret.
    pub fn set(&mut self, key: &str, value: String) {
        self.entries.insert(
            key.to_string(),
            Entry {
                value,
                shape: Shape::Set,
                secret: false,
                refs: Vec::new(),
            },
        );
    }

    /// Every `{ env = "NAME" }` reference, as `(key, NAME)`, in key order.
    pub fn references(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .flat_map(|(key, entry)| entry.refs.iter().map(move |var| (key.as_str(), var.as_str())))
    }

    /// Every key and value, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(key, entry)| (key.as_str(), entry.value.as_str()))
    }

    /// Every key and the shape of the value the manifest wrote for it, in
    /// key order.
    pub fn shapes(&self) -> impl Iterator<Item = (&str, Shape)> {
        self.entries.iter().map(|(key, entry)| (key.as_str(), entry.shape))
    }
}

/// The kind of value a config key holds, as the manifest wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A string, or a `{ env = "NAME" }` secret.
    String,
    /// A whole number.
    Int,
    /// A number with a fraction.
    Float,
    /// `true` or `false`.
    Bool,
    /// A list of strings, or an empty list.
    Strings,
    /// Another list.
    List,
    /// A table.
    Table,
    /// A value a setting set, already read as the setting's type.
    Set,
}

impl Shape {
    fn of(value: &toml::Value) -> Self {
        let text = |value: &toml::Value| match value {
            toml::Value::String(_) => true,
            toml::Value::Table(table) => secret_var(table).is_some(),
            _ => false,
        };
        match value {
            toml::Value::String(_) | toml::Value::Datetime(_) => Shape::String,
            toml::Value::Integer(_) => Shape::Int,
            toml::Value::Float(_) => Shape::Float,
            toml::Value::Boolean(_) => Shape::Bool,
            toml::Value::Array(items) if items.iter().all(text) => Shape::Strings,
            toml::Value::Array(_) => Shape::List,
            toml::Value::Table(table) if secret_var(table).is_some() => Shape::String,
            toml::Value::Table(_) => Shape::Table,
        }
    }

    /// What it is, as an error names it: `a string`, `a list`.
    pub fn described(self) -> &'static str {
        match self {
            Shape::String => "a string",
            Shape::Int => "a whole number",
            Shape::Float => "a number with a fraction",
            Shape::Bool => "true or false",
            Shape::Strings => "a list of strings",
            Shape::List => "a list",
            Shape::Table => "a table",
            Shape::Set => "a setting's value",
        }
    }
}

impl fmt::Debug for ResolvedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.entries.iter().map(|(key, entry)| {
                let shown = if entry.secret { "<secret>" } else { entry.value.as_str() };
                (key, shown)
            }))
            .finish()
    }
}

/// Converts a TOML value to JSON, replacing secrets with their values.
/// Records each variable a reference reads in `refs`. Returns the name of
/// an unset variable as the error.
fn to_json(value: &toml::Value, env: &ProcessEnv, refs: &mut Vec<String>) -> Result<Json, String> {
    Ok(match value {
        toml::Value::String(text) => Json::String(text.clone()),
        toml::Value::Integer(number) => Json::from(*number),
        toml::Value::Float(number) => Json::from(*number),
        toml::Value::Boolean(flag) => Json::Bool(*flag),
        toml::Value::Datetime(datetime) => Json::String(datetime.to_string()),
        toml::Value::Array(items) => Json::Array(
            items
                .iter()
                .map(|item| to_json(item, env, refs))
                .collect::<Result<_, _>>()?,
        ),
        toml::Value::Table(table) => {
            if let Some(var) = secret_var(table) {
                refs.push(var.to_string());
                let value = env.var(var).ok_or_else(|| var.to_string())?;
                return Ok(Json::String(value.to_string()));
            }
            Json::Object(
                table
                    .iter()
                    .map(|(key, item)| Ok((key.clone(), to_json(item, env, refs)?)))
                    .collect::<Result<_, String>>()?,
            )
        }
    })
}

/// The variable a `{ env = "NAME" }` table reads, if `table` is one.
fn secret_var(table: &toml::Table) -> Option<&str> {
    match (table.len(), table.get("env")) {
        (1, Some(toml::Value::String(var))) => Some(var),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> HookConfig {
        HookConfig {
            table: toml::from_str(text).unwrap(),
            location: crate::SourceFile::new("aw.toml", text).location(0..1),
        }
    }

    #[test]
    fn strings_pass_through_and_the_rest_is_json() {
        let config = config("model = \"m\"\nmax = 3\nstream = true\nlist = [1, 2]\nnested = { a = { b = \"c\" } }");
        let resolved = ResolvedConfig::resolve(&config, "h", &ProcessEnv::new("/")).unwrap();
        assert_eq!(resolved.get("model"), Some("m"));
        assert_eq!(resolved.get("max"), Some("3"));
        assert_eq!(resolved.get("stream"), Some("true"));
        assert_eq!(resolved.get("list"), Some("[1,2]"));
        assert_eq!(resolved.get("nested"), Some(r#"{"a":{"b":"c"}}"#));
    }

    #[test]
    fn secrets_resolve_anywhere_and_stay_out_of_debug() {
        let config = config("api_key = { env = \"KEY\" }\nheaders = { auth = { env = \"KEY\" } }\nplain = \"p\"");
        let env = ProcessEnv::new("/").with_var("KEY", "s3cret");
        let resolved = ResolvedConfig::resolve(&config, "h", &env).unwrap();
        assert_eq!(resolved.get("api_key"), Some("s3cret"));
        assert_eq!(resolved.get("headers"), Some(r#"{"auth":"s3cret"}"#));
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(debug.contains("\"plain\": \"p\""), "{debug}");
    }

    #[test]
    fn missing_secret_names_the_variable() {
        let config = config("api_key = { env = \"MISSING_KEY\" }");
        let error = ResolvedConfig::resolve(&config, "model", &ProcessEnv::new("/")).unwrap_err();
        match error {
            ManifestError::MissingSecret { hook, var, .. } => {
                assert_eq!((hook.as_str(), var.as_str()), ("model", "MISSING_KEY"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tables_with_more_keys_are_not_secrets() {
        let config = config("t = { env = \"X\", other = 1 }");
        let resolved = ResolvedConfig::resolve(&config, "h", &ProcessEnv::new("/")).unwrap();
        assert_eq!(resolved.get("t"), Some(r#"{"env":"X","other":1}"#));
    }
}
