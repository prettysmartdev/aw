//! The config keys a component declares in its `aw:metadata` (`"config"`),
//! and checking a hook's config against them.

use serde::Deserialize;
use serde_json::Value as Json;

use crate::config::Shape;
use crate::manifest::ManifestError;
use crate::metadata::{ComponentMetadata, MetadataError};
use crate::resolve::ResolvedHook;

/// One config key a component reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigKeyDecl {
    /// The key, as `config = { … }` names it.
    pub key: String,
    /// What it does.
    pub doc: String,
    /// The values it takes.
    pub ty: ConfigType,
    /// Its value when the manifest leaves it out, if fixed.
    pub default: Option<Json>,
    /// Its value when left out, in words, when it is worked out at run time.
    pub default_doc: Option<String>,
    /// Whether the hook cannot start without it.
    pub required: bool,
    /// Whether it holds a secret, written as `{ env = "NAME" }`.
    pub secret: bool,
    /// Whether aw sets it itself, so it is not offered to the model.
    pub hidden: bool,
}

impl ConfigKeyDecl {
    /// Its default as a manifest writes it, such as `["sh", "-c"]`, or in
    /// words when it is worked out at run time.
    pub fn default_text(&self) -> Option<String> {
        match (&self.default, &self.default_doc) {
            (Some(default), _) => Some(toml_text(default)),
            (None, Some(text)) => Some(text.clone()),
            (None, None) => None,
        }
    }

    /// A value of its type, as a manifest writes it, for an example: its
    /// default, unless that is empty and so shows nothing of the shape.
    pub fn example(&self) -> String {
        let empty = |value: &Json| match value {
            Json::String(text) => text.is_empty(),
            Json::Array(items) => items.is_empty(),
            Json::Object(table) => table.is_empty(),
            _ => false,
        };
        if let Some(default) = self.default.as_ref().filter(|default| !empty(default)) {
            return toml_text(default);
        }
        match &self.ty {
            ConfigType::String if self.secret => "{ env = \"NAME\" }".to_string(),
            ConfigType::String => "\"…\"".to_string(),
            ConfigType::Bool => "true".to_string(),
            ConfigType::Int => "1".to_string(),
            ConfigType::Float => "1.0".to_string(),
            ConfigType::Strings => "[\"…\"]".to_string(),
            ConfigType::Enum(values) => values
                .first()
                .map_or_else(String::new, |value| toml_text(&Json::from(value.as_str()))),
            ConfigType::Json => "{ … }".to_string(),
        }
    }
}

/// `value` as TOML writes it inline.
fn toml_text(value: &Json) -> String {
    match toml::Value::try_from(value) {
        Ok(value) => value.to_string(),
        Err(_) => value.to_string(),
    }
}

/// The values a config key takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigType {
    /// Any text.
    String,
    /// `true` or `false`.
    Bool,
    /// A whole number.
    Int,
    /// A number.
    Float,
    /// A list of strings.
    Strings,
    /// One of a fixed set of strings.
    Enum(Vec<String>),
    /// Any TOML value; the key's doc says its shape.
    Json,
}

impl ConfigType {
    /// What it takes, as a sentence says it: `a list of strings`.
    pub fn described(&self) -> String {
        match self {
            ConfigType::String => "a string".to_string(),
            ConfigType::Bool => "true or false".to_string(),
            ConfigType::Int => "a whole number".to_string(),
            ConfigType::Float => "a number".to_string(),
            ConfigType::Strings => "a list of strings".to_string(),
            ConfigType::Enum(values) => {
                let values: Vec<String> = values.iter().map(|value| format!("\"{value}\"")).collect();
                format!("one of {}", values.join(", "))
            }
            ConfigType::Json => "a table or list, as its description says".to_string(),
        }
    }

    fn accepts(&self, shape: Shape) -> bool {
        matches!(
            (self, shape),
            (_, Shape::Set)
                | (ConfigType::Json, _)
                | (ConfigType::String | ConfigType::Enum(_), Shape::String)
                | (ConfigType::Bool, Shape::Bool)
                | (ConfigType::Int, Shape::Int)
                | (ConfigType::Float, Shape::Float | Shape::Int)
                | (ConfigType::Strings, Shape::Strings)
        )
    }

    fn accepts_default(&self, value: &Json) -> bool {
        match self {
            ConfigType::String => value.is_string(),
            ConfigType::Bool => value.is_boolean(),
            ConfigType::Int => value.is_i64() || value.is_u64(),
            ConfigType::Float => value.is_number(),
            ConfigType::Strings => value.as_array().is_some_and(|items| items.iter().all(Json::is_string)),
            ConfigType::Enum(values) => value
                .as_str()
                .is_some_and(|value| values.iter().any(|known| known == value)),
            ConfigType::Json => !value.is_null(),
        }
    }
}

/// What is wrong with one key of a hook's config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigProblem {
    /// The component declares no such key.
    Unknown {
        /// The keys it declares, without those aw sets itself.
        declared: Vec<String>,
    },
    /// The value is not of the key's type.
    Type {
        /// What the key takes.
        takes: ConfigType,
        /// What the manifest wrote.
        found: Shape,
        /// The key's doc.
        doc: String,
        /// A value it takes, as a manifest writes it.
        example: String,
    },
    /// The value is a string the key does not take.
    NotOneOf {
        /// The values it takes.
        takes: ConfigType,
        /// The key's doc.
        doc: String,
        /// A value it takes, as a manifest writes it.
        example: String,
    },
    /// A required key is missing.
    Missing {
        /// What the key takes.
        takes: ConfigType,
        /// The key's doc.
        doc: String,
        /// A value it takes, as a manifest writes it.
        example: String,
    },
}

impl ConfigProblem {
    /// The error's sentence.
    pub fn sentence(&self, hook: &str, key: &str) -> String {
        match self {
            ConfigProblem::Unknown { .. } => format!("hook `{hook}` has no config key `{key}`"),
            ConfigProblem::Type { takes, found, .. } => format!(
                "hook `{hook}`'s config `{key}` must be {}, not {}",
                takes.described(),
                found.described()
            ),
            ConfigProblem::NotOneOf { takes, .. } => {
                format!("hook `{hook}`'s config `{key}` must be {}", takes.described())
            }
            ConfigProblem::Missing { .. } => format!("hook `{hook}` needs config `{key}`"),
        }
    }

    /// How to fix it.
    pub fn fix(&self, key: &str) -> String {
        match self {
            ConfigProblem::Unknown { declared } if declared.is_empty() => {
                format!("remove `{key}`: the hook's component reads no config")
            }
            ConfigProblem::Unknown { declared } => format!("use one of: {}", declared.join(", ")),
            ConfigProblem::Type { doc, example, .. }
            | ConfigProblem::NotOneOf { doc, example, .. }
            | ConfigProblem::Missing { doc, example, .. } => {
                format!("write it as `{key} = {example}`. `{key}`: {doc}")
            }
        }
    }
}

/// Checks `hook`'s config against the keys its component declares: every
/// key is declared and of its type, and every required key is set. A
/// component that declares no keys is not checked; a required key that is
/// also a setting may come from a flag, so it may be left out.
pub fn check_config(hook: &ResolvedHook, metadata: &ComponentMetadata) -> Result<(), ManifestError> {
    let Some(decls) = &metadata.config else {
        return Ok(());
    };
    let error = |key: &str, problem| ManifestError::InvalidConfig {
        hook: hook.name.clone(),
        key: key.to_string(),
        problem: Box::new(problem),
        location: hook.written.config.clone().map(Box::new),
    };
    for (key, shape) in hook.config.shapes() {
        let Some(decl) = decls.iter().find(|decl| decl.key == key) else {
            let declared = decls
                .iter()
                .filter(|decl| !decl.hidden)
                .map(|decl| decl.key.clone())
                .collect();
            return Err(error(key, ConfigProblem::Unknown { declared }));
        };
        if !decl.ty.accepts(shape) {
            return Err(error(
                key,
                ConfigProblem::Type {
                    takes: decl.ty.clone(),
                    found: shape,
                    doc: decl.doc.clone(),
                    example: decl.example(),
                },
            ));
        }
        if let (ConfigType::Enum(values), Shape::String, Some(value)) = (&decl.ty, shape, hook.config.get(key))
            && !values.iter().any(|known| known == value)
        {
            return Err(error(
                key,
                ConfigProblem::NotOneOf {
                    takes: decl.ty.clone(),
                    doc: decl.doc.clone(),
                    example: decl.example(),
                },
            ));
        }
    }
    for decl in decls.iter().filter(|decl| decl.required) {
        let set = hook.config.get(&decl.key).is_some();
        let setting = metadata.settings.iter().any(|setting| setting.key == decl.key);
        if !set && !setting {
            return Err(error(
                &decl.key,
                ConfigProblem::Missing {
                    takes: decl.ty.clone(),
                    doc: decl.doc.clone(),
                    example: decl.example(),
                },
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    key: String,
    doc: String,
    #[serde(rename = "type")]
    ty: RawType,
    #[serde(default)]
    default: Option<Json>,
    #[serde(default)]
    default_doc: Option<String>,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    hidden: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawType {
    Name(String),
    Enum {
        #[serde(rename = "enum")]
        values: Vec<String>,
    },
}

/// Parses the `config` list of one `aw:metadata` object into `known`.
pub(crate) fn parse_config(values: Vec<Json>, known: &mut Vec<ConfigKeyDecl>) -> Result<(), MetadataError> {
    for value in values {
        let key = value.get("key").and_then(Json::as_str).unwrap_or("?").to_string();
        let invalid = |reason: String| MetadataError::InvalidConfigKey {
            key: key.clone(),
            reason,
        };
        let raw: RawKey = serde_json::from_value(value).map_err(|error| invalid(error.to_string()))?;
        let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if raw.key.is_empty() || !raw.key.chars().all(bare) {
            return Err(invalid(
                "its key must be a bare TOML key: letters, digits, `-` and `_`".to_string(),
            ));
        }
        if raw.doc.trim().is_empty() {
            return Err(invalid("its doc is empty".to_string()));
        }
        let ty = match raw.ty {
            RawType::Name(name) => match name.as_str() {
                "string" => ConfigType::String,
                "bool" => ConfigType::Bool,
                "int" => ConfigType::Int,
                "float" => ConfigType::Float,
                "strings" => ConfigType::Strings,
                "json" => ConfigType::Json,
                other => {
                    return Err(invalid(format!(
                        "its type `{other}` is not `string`, `bool`, `int`, `float`, `strings`, `json` or `{{\"enum\": […]}}`"
                    )));
                }
            },
            RawType::Enum { values } if values.is_empty() => {
                return Err(invalid("its `enum` lists no values".to_string()));
            }
            RawType::Enum { values } => ConfigType::Enum(values),
        };
        if raw.default.is_some() && raw.default_doc.is_some() {
            return Err(invalid("it has both `default` and `default_doc`".to_string()));
        }
        if let Some(default) = &raw.default
            && !ty.accepts_default(default)
        {
            return Err(invalid(format!("its default {default} is not {}", ty.described())));
        }
        if raw.required && (raw.default.is_some() || raw.default_doc.is_some()) {
            return Err(invalid("a required key has no default".to_string()));
        }
        if raw.secret && ty != ConfigType::String {
            return Err(invalid("a secret is a string".to_string()));
        }
        if known.iter().any(|other| other.key == raw.key) {
            return Err(invalid("it is declared twice".to_string()));
        }
        known.push(ConfigKeyDecl {
            key: raw.key,
            doc: raw.doc,
            ty,
            default: raw.default,
            default_doc: raw.default_doc,
            required: raw.required,
            secret: raw.secret,
            hidden: raw.hidden,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(json: &str) -> Result<ComponentMetadata, MetadataError> {
        ComponentMetadata::parse([json.as_bytes()])
    }

    #[test]
    fn declared_keys_are_read() {
        let parsed = metadata(
            r#"{"aw":1,"config":[{"key":"shell","doc":"The shell.","type":"strings","default":["sh","-c"]},{"key":"api_key","doc":"The key.","type":"string","required":true,"secret":true},{"key":"who","doc":"Who.","type":{"enum":["deny","client"]},"default":"deny"},{"key":"agent","doc":"UA.","type":"string","default_doc":"aw/<version>"}]}"#,
        )
        .unwrap();
        let config = parsed.config.unwrap();
        assert_eq!(config.len(), 4);
        assert_eq!(config[0].default_text().as_deref(), Some(r#"["sh", "-c"]"#));
        assert_eq!(config[0].ty.described(), "a list of strings");
        assert_eq!(config[1].example(), r#"{ env = "NAME" }"#);
        assert_eq!(config[2].ty.described(), r#"one of "deny", "client""#);
        assert_eq!(config[3].default_text().as_deref(), Some("aw/<version>"));
        assert_eq!(metadata(r#"{"config":[]}"#).unwrap().config, Some(Vec::new()));
        assert_eq!(metadata(r#"{"settings":[]}"#).unwrap().config, None);
    }

    #[test]
    fn invalid_declarations_say_why() {
        let cases = [
            (r#"{"key":"a b","doc":"D.","type":"string"}"#, "bare TOML key"),
            (r#"{"key":"a","doc":" ","type":"string"}"#, "doc is empty"),
            (r#"{"key":"a","doc":"D.","type":"list"}"#, "is not `string`"),
            (r#"{"key":"a","doc":"D.","type":{"enum":[]}}"#, "lists no values"),
            (
                r#"{"key":"a","doc":"D.","type":"int","default":"x"}"#,
                "is not a whole number",
            ),
            (
                r#"{"key":"a","doc":"D.","type":"int","default":1,"required":true}"#,
                "no default",
            ),
            (
                r#"{"key":"a","doc":"D.","type":"int","secret":true}"#,
                "a secret is a string",
            ),
            (r#"{"key":"a","doc":"D.","type":"int","extra":1}"#, "unknown field"),
        ];
        for (key, reason) in cases {
            let error = metadata(&format!(r#"{{"config":[{key}]}}"#)).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
            assert!(matches!(error, MetadataError::InvalidConfigKey { .. }), "{error:?}");
        }
        let twice = metadata(
            r#"{"config":[{"key":"a","doc":"D.","type":"int"}]}{"config":[{"key":"a","doc":"D.","type":"int"}]}"#,
        )
        .unwrap_err();
        assert!(twice.to_string().contains("declared twice"), "{twice}");
    }
}
