//! The config keys a component declares in its `aw:metadata` (`"config"`),
//! and checking a hook's config against them, at every depth.
//!
//! The grammar is `aspec/architecture/wit.md` "Component metadata": scalar
//! types, `secret`, `{"list": T}`, `{"map": T}` (free-form keys),
//! `{"table": [...]}` (closed keys) and `any`, which may take secret
//! references anywhere inside it.

use std::collections::BTreeSet;

use serde_json::{Map, Value as Json, json};

use crate::config::{ConfigPath, Shape, render_key};
use crate::manifest::ManifestError;
use crate::metadata::{ComponentMetadata, MetadataError};
use crate::resolve::ResolvedHook;

/// How deep a type may nest.
const MAX_DEPTH: usize = 16;

/// One config key a component reads, at the top level or inside a
/// `table`.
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
    /// Whether aw sets it itself, so it is not offered to the model. Only a
    /// top-level key is hidden.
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

    /// The key of a `table`, as a component's `aw:metadata` writes it.
    fn declared(&self) -> Json {
        let mut entry = json!({ "key": self.key, "doc": self.doc, "type": self.ty.declared() });
        if let Some(default) = &self.default {
            entry["default"] = default.clone();
        }
        if let Some(text) = &self.default_doc {
            entry["default_doc"] = json!(text);
        }
        if self.required {
            entry["required"] = json!(true);
        }
        entry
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
        self.ty.example()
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
    /// A string, or a secret reference: the only place a reference is
    /// accepted, besides `Any { secrets: true }`.
    Secret,
    /// One of a fixed set of strings.
    Enum(Vec<String>),
    /// A list, each item of this type. `"strings"` is a list of strings.
    List(Box<ConfigType>),
    /// A free-form table: any keys, each value of this type.
    Map(Box<ConfigType>),
    /// A closed table: only these keys.
    Table(Vec<ConfigKeyDecl>),
    /// Any value; the key's doc says its shape. With `secrets`, references
    /// are accepted anywhere inside it. `"json"` is `any` without secrets.
    Any {
        /// Whether references are accepted anywhere inside it.
        secrets: bool,
    },
}

impl ConfigType {
    /// What it takes, as a sentence says it: `a list of strings`.
    pub fn described(&self) -> String {
        match self {
            ConfigType::String => "a string".to_string(),
            ConfigType::Bool => "true or false".to_string(),
            ConfigType::Int => "a whole number".to_string(),
            ConfigType::Float => "a number".to_string(),
            ConfigType::Secret => "a string or a secret { env = \"NAME\" }".to_string(),
            ConfigType::Enum(values) => {
                let values: Vec<String> = values.iter().map(|value| format!("\"{value}\"")).collect();
                format!("one of {}", values.join(", "))
            }
            ConfigType::List(item) => match item.as_ref() {
                ConfigType::String => "a list of strings".to_string(),
                ConfigType::Int => "a list of whole numbers".to_string(),
                ConfigType::Float => "a list of numbers".to_string(),
                ConfigType::Bool => "a list of true or false values".to_string(),
                ConfigType::Secret => "a list of strings or secrets".to_string(),
                other => format!("a list, each item {}", other.described()),
            },
            ConfigType::Map(value) => format!("a table of names to {}", value.described()),
            ConfigType::Table(keys) if keys.is_empty() => "an empty table".to_string(),
            ConfigType::Table(keys) => {
                let keys: Vec<String> = keys.iter().map(|key| format!("`{}`", key.key)).collect();
                match keys.split_last() {
                    Some((last, rest)) if !rest.is_empty() => format!("a table of {} and {last}", rest.join(", ")),
                    _ => format!("a table of {}", keys.join("")),
                }
            }
            ConfigType::Any { secrets: false } => "any value, as its description says".to_string(),
            ConfigType::Any { secrets: true } => {
                "any value, as its description says, with secrets { env = \"NAME\" } anywhere in it".to_string()
            }
        }
    }

    /// The type as a component's `aw:metadata` writes it, such as
    /// `{"map": "secret"}`.
    pub fn declared(&self) -> Json {
        match self {
            ConfigType::String => json!("string"),
            ConfigType::Bool => json!("bool"),
            ConfigType::Int => json!("int"),
            ConfigType::Float => json!("float"),
            ConfigType::Secret => json!("secret"),
            ConfigType::Enum(values) => json!({ "enum": values }),
            ConfigType::List(item) => json!({ "list": item.declared() }),
            ConfigType::Map(value) => json!({ "map": value.declared() }),
            ConfigType::Table(keys) => {
                let keys: Vec<Json> = keys.iter().map(ConfigKeyDecl::declared).collect();
                json!({ "table": keys })
            }
            ConfigType::Any { secrets: false } => json!("any"),
            ConfigType::Any { secrets: true } => json!({ "any": { "secrets": true } }),
        }
    }

    /// A value of this type as TOML writes it inline, for an example.
    pub fn example(&self) -> String {
        match self {
            ConfigType::String => "\"…\"".to_string(),
            ConfigType::Bool => "true".to_string(),
            ConfigType::Int => "1".to_string(),
            ConfigType::Float => "1.0".to_string(),
            ConfigType::Secret => "{ env = \"NAME\" }".to_string(),
            ConfigType::Enum(values) => values
                .first()
                .map_or_else(String::new, |value| toml_text(&Json::from(value.as_str()))),
            ConfigType::List(item) => format!("[{}]", item.example()),
            ConfigType::Map(value) => format!("{{ name = {} }}", value.example()),
            ConfigType::Table(keys) => {
                let required: Vec<&ConfigKeyDecl> = keys.iter().filter(|key| key.required).collect();
                let shown: Vec<&ConfigKeyDecl> = if required.is_empty() {
                    keys.iter().take(1).collect()
                } else {
                    required
                };
                if shown.is_empty() {
                    return "{}".to_string();
                }
                let pairs: Vec<String> = shown
                    .iter()
                    .map(|key| format!("{} = {}", render_key(&key.key), key.ty.example()))
                    .collect();
                format!("{{ {} }}", pairs.join(", "))
            }
            ConfigType::Any { .. } => "{ … }".to_string(),
        }
    }

    /// Whether it accepts a secret reference anywhere: it is `secret`, or
    /// `any` with secrets, or holds one of them.
    pub fn takes_secrets(&self) -> bool {
        match self {
            ConfigType::Secret | ConfigType::Any { secrets: true } => true,
            ConfigType::List(inner) | ConfigType::Map(inner) => inner.takes_secrets(),
            ConfigType::Table(keys) => keys.iter().any(|key| key.ty.takes_secrets()),
            _ => false,
        }
    }

    /// Where it accepts references, rendered like paths from `at`: `*` for
    /// a map key, `[*]` for a list item, `.**` after an `any` with secrets.
    /// Such as `api_key`, `headers.*.*`, `mcpServers.*.**`.
    pub fn secret_positions(&self, at: &ConfigPath) -> Vec<String> {
        let mut out = Vec::new();
        self.positions(&at.to_string(), &mut out);
        out
    }

    fn positions(&self, at: &str, out: &mut Vec<String>) {
        match self {
            ConfigType::Secret => out.push(at.to_string()),
            ConfigType::Any { secrets: true } => out.push(format!("{at}.**")),
            ConfigType::List(item) => item.positions(&format!("{at}[*]"), out),
            ConfigType::Map(value) => value.positions(&format!("{at}.*"), out),
            ConfigType::Table(keys) => {
                for key in keys {
                    key.ty.positions(&format!("{at}.{}", render_key(&key.key)), out);
                }
            }
            _ => {}
        }
    }

    fn accepts_default(&self, value: &Json) -> bool {
        match self {
            ConfigType::String | ConfigType::Secret => value.is_string(),
            ConfigType::Bool => value.is_boolean(),
            ConfigType::Int => value.is_i64() || value.is_u64(),
            ConfigType::Float => value.is_number(),
            ConfigType::Enum(values) => value
                .as_str()
                .is_some_and(|value| values.iter().any(|known| known == value)),
            ConfigType::List(item) => value
                .as_array()
                .is_some_and(|items| items.iter().all(|value| item.accepts_default(value))),
            ConfigType::Map(inner) => value
                .as_object()
                .is_some_and(|table| table.values().all(|value| inner.accepts_default(value))),
            ConfigType::Table(keys) => value.as_object().is_some_and(|table| {
                keys.iter()
                    .filter(|key| key.required)
                    .all(|key| table.contains_key(&key.key))
                    && table.iter().all(|(name, value)| {
                        keys.iter()
                            .find(|key| key.key == *name)
                            .is_some_and(|key| key.ty.accepts_default(value))
                    })
            }),
            ConfigType::Any { .. } => !value.is_null(),
        }
    }
}

/// What is wrong with a table that is at a secret position, or that nearly
/// reads like a reference inside `any` with secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MalformedReason {
    /// Keys other than `env` and `format`, sorted.
    ExtraKeys(Vec<String>),
    /// `format` is not a string.
    FormatNotAString,
    /// `env` is not a string.
    EnvNotAString,
    /// A table without `env` where a secret goes.
    NotAReference,
    /// `env` is not a variable name.
    InvalidName(String),
}

impl MalformedReason {
    /// Why, as the error's sentence ends.
    pub fn reason(&self) -> String {
        match self {
            MalformedReason::ExtraKeys(keys) if keys.len() == 1 => {
                format!("it has the unknown key `{}`", keys[0])
            }
            MalformedReason::ExtraKeys(keys) => {
                let keys: Vec<String> = keys.iter().map(|key| format!("`{key}`")).collect();
                format!("it has the unknown keys {}", keys.join(", "))
            }
            MalformedReason::FormatNotAString => "its `format` is not a string".to_string(),
            MalformedReason::EnvNotAString => "its `env` is not a string".to_string(),
            MalformedReason::NotAReference => "it is a table without `env`".to_string(),
            MalformedReason::InvalidName(name) => format!("`{name}` is not a variable name"),
        }
    }

    /// The key of the reference the error points at, if one.
    pub fn offending_key(&self) -> Option<&str> {
        match self {
            MalformedReason::ExtraKeys(keys) => keys.first().map(String::as_str),
            MalformedReason::FormatNotAString => Some("format"),
            MalformedReason::EnvNotAString | MalformedReason::InvalidName(_) => Some("env"),
            MalformedReason::NotAReference => None,
        }
    }
}

/// What is wrong with one value of a hook's config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigProblem {
    /// The table it is in declares no such key.
    Unknown {
        /// The keys the table declares; at the top level, without those aw
        /// sets itself.
        declared: Vec<String>,
    },
    /// The value is not of its type.
    Type {
        /// What it takes.
        takes: ConfigType,
        /// What the manifest wrote, described.
        found: &'static str,
        /// The doc of the nearest declared key.
        doc: String,
        /// A value it takes, as a manifest writes it.
        example: String,
    },
    /// The value is a string it does not take.
    NotOneOf {
        /// The values it takes.
        takes: ConfigType,
        /// The doc of the nearest declared key.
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
    /// A secret reference where the component takes none.
    SecretNotAllowed {
        /// The variable it reads.
        var: String,
        /// What the position takes.
        takes: ConfigType,
        /// Where the component takes secrets, rendered.
        secret_positions: Vec<String>,
    },
    /// A table that is not a valid reference where one is read.
    MalformedSecret {
        /// What is wrong with it.
        reason: MalformedReason,
    },
}

/// How to write a secret reference, the fix of a malformed one.
pub const SECRET_FIX: &str =
    "a secret is written { env = \"NAME\" }, with an optional format: { env = \"NAME\", format = \"Bearer {}\" }";

impl ConfigProblem {
    /// The error's sentence, for the value at `path` of `hook`'s config.
    pub fn sentence(&self, hook: &str, path: &ConfigPath) -> String {
        let parent = path.parent().map(|parent| parent.to_string()).unwrap_or_default();
        let key = path.last();
        let nested = path.depth() > 1;
        match self {
            ConfigProblem::Unknown { .. } if nested => {
                format!("hook `{hook}`'s config `{parent}` has an unknown key `{key}`")
            }
            ConfigProblem::Unknown { .. } => format!("hook `{hook}` has no config key `{key}`"),
            ConfigProblem::Type { takes, found, .. } => {
                format!(
                    "hook `{hook}`'s config `{path}` must be {}, not {found}",
                    takes.described()
                )
            }
            ConfigProblem::NotOneOf { takes, .. } => {
                format!("hook `{hook}`'s config `{path}` must be {}", takes.described())
            }
            ConfigProblem::Missing { .. } if nested => {
                format!("hook `{hook}`'s config `{parent}` needs key `{key}`")
            }
            ConfigProblem::Missing { .. } => format!("hook `{hook}` needs config `{key}`"),
            ConfigProblem::SecretNotAllowed { var, .. } => {
                format!("hook `{hook}`'s config `{path}` reads ${var}, and `{path}` takes no secret")
            }
            ConfigProblem::MalformedSecret { reason } => format!(
                "hook `{hook}`'s config `{path}` is not a valid secret reference: {}",
                reason.reason()
            ),
        }
    }

    /// How to fix it.
    pub fn fix(&self, path: &ConfigPath) -> String {
        let key = path.last();
        let nested = path.depth() > 1;
        match self {
            ConfigProblem::Unknown { declared } if declared.is_empty() && nested => {
                let parent = path.parent().map(|parent| parent.to_string()).unwrap_or_default();
                format!("remove `{key}`: `{parent}` takes no keys")
            }
            ConfigProblem::Unknown { declared } if declared.is_empty() => {
                format!("remove `{key}`: the hook's component reads no config")
            }
            ConfigProblem::Unknown { declared } => format!("use one of: {}", declared.join(", ")),
            ConfigProblem::Type { doc, example, .. }
            | ConfigProblem::NotOneOf { doc, example, .. }
            | ConfigProblem::Missing { doc, example, .. } => {
                let top = render_key(path.top());
                if !nested {
                    format!("write it as `{key} = {example}`. `{key}`: {doc}")
                } else if path.is_item() && !matches!(self, ConfigProblem::Missing { .. }) {
                    format!("write each item as {example}. `{top}`: {doc}")
                } else {
                    format!("write it as `{path} = {example}`. `{top}`: {doc}")
                }
            }
            ConfigProblem::SecretNotAllowed {
                takes,
                secret_positions,
                ..
            } if secret_positions.is_empty() => format!(
                "write a literal value ({}): the hook's component takes no secrets in its config",
                takes.described()
            ),
            ConfigProblem::SecretNotAllowed {
                takes,
                secret_positions,
                ..
            } => format!(
                "write a literal value ({}), or put the secret where the component takes one: {}",
                takes.described(),
                secret_positions.join(", ")
            ),
            ConfigProblem::MalformedSecret { .. } => SECRET_FIX.to_string(),
        }
    }

    /// Where the error points, given where each part of the config is
    /// written: an unknown key at the key, a missing key at the table that
    /// lacks it, a malformed reference at its first offending key, anything
    /// else at the value.
    fn location(
        &self,
        path: &ConfigPath,
        locations: &crate::config::ConfigLocations,
    ) -> Option<crate::source::Location> {
        match self {
            ConfigProblem::Unknown { .. } => locations.key(path),
            ConfigProblem::Missing { .. } => path.parent().and_then(|parent| locations.value(&parent)),
            ConfigProblem::MalformedSecret { reason } => match reason.offending_key() {
                Some(key) => locations.key(&path.child(key)),
                None => locations.value(path),
            },
            _ => locations.value(path),
        }
    }
}

/// Checks `hook`'s config against the keys its component declares, at
/// every depth: every key is declared and of its type, every required key
/// is set, and secret references are only where the component takes them.
/// A required top-level key that is also a setting may come from a flag,
/// so it may be left out.
///
/// A component that declares no keys is not checked against a schema, but
/// a table that nearly reads like a reference is still refused, so a typo
/// never turns a secret into a literal.
pub fn check_config(hook: &ResolvedHook, metadata: &ComponentMetadata) -> Result<(), ManifestError> {
    let error = |path: ConfigPath, problem: ConfigProblem| {
        let location = problem
            .location(&path, &hook.written.config_locations)
            .or_else(|| hook.written.config.clone());
        ManifestError::InvalidConfig {
            hook: hook.name.clone(),
            path,
            problem: Box::new(problem),
            location: location.map(Box::new),
        }
    };
    let Some(decls) = &metadata.config else {
        let any = ConfigType::Any { secrets: true };
        for (key, shape) in hook.config.shapes() {
            walk(&any, shape, &ConfigPath::key(key), false, "").map_err(|(path, problem)| error(path, problem))?;
        }
        return Ok(());
    };
    let positions = || {
        decls
            .iter()
            .flat_map(|decl| decl.ty.secret_positions(&ConfigPath::key(&decl.key)))
            .collect::<Vec<_>>()
    };
    for (key, shape) in hook.config.shapes() {
        let at = ConfigPath::key(key);
        let Some(decl) = decls.iter().find(|decl| decl.key == key) else {
            let declared = decls
                .iter()
                .filter(|decl| !decl.hidden)
                .map(|decl| decl.key.clone())
                .collect();
            return Err(error(at, ConfigProblem::Unknown { declared }));
        };
        walk(&decl.ty, shape, &at, false, &decl.doc).map_err(|(path, mut problem)| {
            match &mut problem {
                ConfigProblem::SecretNotAllowed { secret_positions, .. } => *secret_positions = positions(),
                ConfigProblem::Type { example, .. } | ConfigProblem::NotOneOf { example, .. } if path.depth() == 1 => {
                    *example = decl.example();
                }
                _ => {}
            }
            error(path, problem)
        })?;
    }
    for decl in decls.iter().filter(|decl| decl.required) {
        let set = hook.config.contains(&decl.key);
        let setting = metadata.settings.iter().any(|setting| setting.key == decl.key);
        if !set && !setting {
            return Err(error(
                ConfigPath::key(&decl.key),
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

/// Checks one value against one type, as a literal from `at` down; used by
/// [`check_config`] and for settings. `under_secrets` says the value is
/// inside an `any` that takes secrets. The problem's `doc` is empty and a
/// `SecretNotAllowed` lists no positions: the caller knows them.
pub fn check_value(
    ty: &ConfigType,
    shape: &Shape,
    at: &ConfigPath,
    under_secrets: bool,
) -> Result<(), (ConfigPath, ConfigProblem)> {
    walk(ty, shape, at, under_secrets, "")
}

type Checked = Result<(), (ConfigPath, ConfigProblem)>;

/// Whether a table read as data nearly reads like a reference: it has a
/// scalar `env`, including case mistakes. MCP's `env` dictionary remains
/// data; its values are walked separately.
fn near_miss(table: &std::collections::BTreeMap<String, Shape>) -> bool {
    table
        .iter()
        .any(|(key, value)| key.eq_ignore_ascii_case("env") && !matches!(value, Shape::Table(_) | Shape::Secret { .. }))
}

/// Why `table` is not a reference, at a position that reads one.
fn malformed(table: &std::collections::BTreeMap<String, Shape>) -> MalformedReason {
    match table.get("env") {
        None => MalformedReason::NotAReference,
        Some(Shape::String(_)) => {
            let extra: Vec<String> = table
                .keys()
                .filter(|key| !matches!(key.as_str(), "env" | "format"))
                .cloned()
                .collect();
            if extra.is_empty() {
                MalformedReason::FormatNotAString
            } else {
                MalformedReason::ExtraKeys(extra)
            }
        }
        Some(_) => MalformedReason::EnvNotAString,
    }
}

fn walk(ty: &ConfigType, shape: &Shape, at: &ConfigPath, under_secrets: bool, doc: &str) -> Checked {
    let type_error = || {
        Err((
            at.clone(),
            ConfigProblem::Type {
                takes: ty.clone(),
                found: shape.described(),
                doc: doc.to_string(),
                example: ty.example(),
            },
        ))
    };
    if let Shape::Secret { var, .. } = shape {
        return if under_secrets || matches!(ty, ConfigType::Secret | ConfigType::Any { secrets: true }) {
            Ok(())
        } else {
            Err((
                at.clone(),
                ConfigProblem::SecretNotAllowed {
                    var: var.clone(),
                    takes: ty.clone(),
                    secret_positions: Vec::new(),
                },
            ))
        };
    }
    if let Shape::Table(table) = shape {
        let in_secrets = under_secrets || matches!(ty, ConfigType::Any { secrets: true });
        if matches!(ty, ConfigType::Secret) || (in_secrets && near_miss(table)) {
            return Err((
                at.clone(),
                ConfigProblem::MalformedSecret {
                    reason: malformed(table),
                },
            ));
        }
    }
    match (ty, shape) {
        (ConfigType::String | ConfigType::Secret, Shape::String(_))
        | (ConfigType::Bool, Shape::Bool)
        | (ConfigType::Int, Shape::Int)
        | (ConfigType::Float, Shape::Float | Shape::Int) => Ok(()),
        (ConfigType::Enum(values), Shape::String(value)) => {
            if values.iter().any(|known| known == value) {
                Ok(())
            } else {
                Err((
                    at.clone(),
                    ConfigProblem::NotOneOf {
                        takes: ty.clone(),
                        doc: doc.to_string(),
                        example: ty.example(),
                    },
                ))
            }
        }
        (ConfigType::List(item), Shape::List(items)) => {
            for (index, value) in items.iter().enumerate() {
                walk(item, value, &at.item(index), under_secrets, doc)?;
            }
            Ok(())
        }
        (ConfigType::Map(inner), Shape::Table(table)) => {
            for (key, value) in table {
                walk(inner, value, &at.child(key), under_secrets, doc)?;
            }
            Ok(())
        }
        (ConfigType::Table(decls), Shape::Table(table)) => {
            for (key, value) in table {
                let Some(decl) = decls.iter().find(|decl| decl.key == *key) else {
                    return Err((
                        at.child(key),
                        ConfigProblem::Unknown {
                            declared: decls.iter().map(|decl| decl.key.clone()).collect(),
                        },
                    ));
                };
                walk(&decl.ty, value, &at.child(key), under_secrets, &decl.doc)?;
            }
            for decl in decls.iter().filter(|decl| decl.required) {
                if !table.contains_key(&decl.key) {
                    return Err((
                        at.child(&decl.key),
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
        (ConfigType::Any { secrets }, _) => {
            let under = under_secrets || *secrets;
            match shape {
                Shape::List(items) => {
                    for (index, value) in items.iter().enumerate() {
                        walk(ty, value, &at.item(index), under, doc)?;
                    }
                }
                Shape::Table(table) => {
                    for (key, value) in table {
                        walk(ty, value, &at.child(key), under, doc)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        _ => type_error(),
    }
}

/// Parses the `config` list of one `aw:metadata` object into `known`.
pub(crate) fn parse_config(values: Vec<Json>, known: &mut Vec<ConfigKeyDecl>) -> Result<(), MetadataError> {
    for value in values {
        let key = value.get("key").and_then(Json::as_str).unwrap_or("?").to_string();
        let decl = parse_entry(value, None, 1).map_err(|reason| MetadataError::InvalidConfigKey {
            key: key.clone(),
            reason,
        })?;
        if known.iter().any(|other| other.key == decl.key) {
            return Err(MetadataError::InvalidConfigKey {
                key,
                reason: "it is declared twice".to_string(),
            });
        }
        known.push(decl);
    }
    Ok(())
}

/// One entry; `within` is the path of the table it is in, rendered with
/// `*` for map keys, or none at the top level. Errors name the nested key.
fn parse_entry(value: Json, within: Option<&str>, depth: usize) -> Result<ConfigKeyDecl, String> {
    let Json::Object(mut fields) = value else {
        return Err(nested(within, None, "it is not an object".to_string()));
    };
    let name = fields.get("key").and_then(Json::as_str).map(str::to_string);
    let fail = |reason: String| nested(within, name.as_deref(), reason);
    if let Some(unknown) = fields.keys().find(|field| {
        !matches!(
            field.as_str(),
            "key" | "doc" | "type" | "default" | "default_doc" | "required" | "hidden" | "secret"
        )
    }) {
        return Err(fail(format!(
            "unknown field `{unknown}`, expected one of `key`, `doc`, `type`, `default`, `default_doc`, `required`, `hidden`"
        )));
    }
    let key = match fields.remove("key") {
        Some(Json::String(key)) => key,
        _ => return Err(fail("its `key` is not a string".to_string())),
    };
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if key.is_empty() || !key.chars().all(bare) {
        return Err(fail(
            "its key must be a bare TOML key: letters, digits, `-` and `_`".to_string(),
        ));
    }
    let doc = match fields.remove("doc") {
        Some(Json::String(doc)) if !doc.trim().is_empty() => doc,
        Some(Json::String(_)) => return Err(fail("its doc is empty".to_string())),
        _ => return Err(fail("its `doc` is not a string".to_string())),
    };
    let flag = |fields: &mut Map<String, Json>, field: &str| match fields.remove(field) {
        None => Ok(false),
        Some(Json::Bool(value)) => Ok(value),
        Some(_) => Err(format!("its `{field}` is not true or false")),
    };
    let required = flag(&mut fields, "required").map_err(&fail)?;
    if within.is_some() && fields.contains_key("hidden") {
        return Err(fail("only a top-level key is hidden".to_string()));
    }
    if within.is_some() && fields.contains_key("secret") {
        return Err(fail(
            "a secret is a string; the legacy `secret` field is top-level only".to_string(),
        ));
    }
    let hidden = flag(&mut fields, "hidden").map_err(&fail)?;
    let secret = flag(&mut fields, "secret").map_err(&fail)?;
    let here = match within {
        Some(within) => format!("{within}.{}", render_key(&key)),
        None => key.clone(),
    };
    let mut ty = match fields.remove("type") {
        Some(ty) => parse_type(&ty, &here, depth).map_err(&fail)?,
        None => return Err(fail("it has no `type`".to_string())),
    };
    let default = fields.remove("default");
    let default_doc = match fields.remove("default_doc") {
        None => None,
        Some(Json::String(text)) => Some(text),
        Some(_) => return Err(fail("its `default_doc` is not a string".to_string())),
    };
    if within.is_some() && hidden {
        return Err(fail("only a top-level key is hidden".to_string()));
    }
    if secret {
        if within.is_some() || ty != ConfigType::String {
            return Err(fail("a secret is a string".to_string()));
        }
        ty = ConfigType::Secret;
    }
    if default.is_some() && default_doc.is_some() {
        return Err(fail("it has both `default` and `default_doc`".to_string()));
    }
    if let Some(default) = &default
        && !ty.accepts_default(default)
    {
        return Err(fail(format!("its default {default} is not {}", ty.described())));
    }
    if required && (default.is_some() || default_doc.is_some()) {
        return Err(fail("a required key has no default".to_string()));
    }
    Ok(ConfigKeyDecl {
        key,
        doc,
        ty,
        default,
        default_doc,
        required,
        hidden,
    })
}

/// `reason`, naming the nested key it is about.
fn nested(within: Option<&str>, key: Option<&str>, reason: String) -> String {
    match (within, key) {
        (Some(within), Some(key)) => format!("its key `{within}.{}`: {reason}", render_key(key)),
        (Some(within), None) => format!("a key in `{within}`: {reason}"),
        (None, _) => reason,
    }
}

fn parse_type(value: &Json, at: &str, depth: usize) -> Result<ConfigType, String> {
    if depth > MAX_DEPTH {
        return Err(format!("its type nests more than {MAX_DEPTH} levels"));
    }
    match value {
        Json::String(name) => match name.as_str() {
            "string" => Ok(ConfigType::String),
            "bool" => Ok(ConfigType::Bool),
            "int" => Ok(ConfigType::Int),
            "float" => Ok(ConfigType::Float),
            "secret" => Ok(ConfigType::Secret),
            "any" | "json" => Ok(ConfigType::Any { secrets: false }),
            "strings" => Ok(ConfigType::List(Box::new(ConfigType::String))),
            other => Err(format!(
                "its type `{other}` is not `string`, `bool`, `int`, `float`, `secret`, `any`, `strings`, `json`, or an object of `enum`, `list`, `map`, `table` or `any`"
            )),
        },
        Json::Object(object) if object.len() == 1 => {
            let Some((kind, inner)) = object.iter().next() else {
                return Err("its type is an empty object".to_string());
            };
            match kind.as_str() {
                "enum" => {
                    let Some(values) = inner.as_array() else {
                        return Err("its `enum` is not a list of strings".to_string());
                    };
                    if values.is_empty() {
                        return Err("its `enum` lists no values".to_string());
                    }
                    let mut seen = BTreeSet::new();
                    let mut out = Vec::with_capacity(values.len());
                    for value in values {
                        let Some(value) = value.as_str() else {
                            return Err("its `enum` is not a list of strings".to_string());
                        };
                        if !seen.insert(value) {
                            return Err(format!("its `enum` lists `{value}` twice"));
                        }
                        out.push(value.to_string());
                    }
                    Ok(ConfigType::Enum(out))
                }
                "list" => Ok(ConfigType::List(Box::new(parse_type(
                    inner,
                    &format!("{at}[*]"),
                    depth + 1,
                )?))),
                "map" => Ok(ConfigType::Map(Box::new(parse_type(
                    inner,
                    &format!("{at}.*"),
                    depth + 1,
                )?))),
                "table" => {
                    let Some(entries) = inner.as_array() else {
                        return Err("its `table` is not a list of keys".to_string());
                    };
                    let mut keys: Vec<ConfigKeyDecl> = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let decl = parse_entry(entry.clone(), Some(at), depth + 1)?;
                        if keys.iter().any(|other| other.key == decl.key) {
                            return Err(format!(
                                "its key `{at}.{}`: it is declared twice",
                                render_key(&decl.key)
                            ));
                        }
                        keys.push(decl);
                    }
                    Ok(ConfigType::Table(keys))
                }
                "any" => match inner {
                    Json::Object(options) if options.len() == 1 => match options.get("secrets") {
                        Some(Json::Bool(secrets)) => Ok(ConfigType::Any { secrets: *secrets }),
                        _ => Err("its `any` takes only `secrets`, true or false".to_string()),
                    },
                    _ => Err("its `any` takes only `secrets`, true or false".to_string()),
                },
                other => Err(format!(
                    "its type `{{\"{other}\": …}}` is not one of `enum`, `list`, `map`, `table` or `any`"
                )),
            }
        }
        Json::Object(_) => {
            Err("its type object must have exactly one of `enum`, `list`, `map`, `table` or `any`".to_string())
        }
        _ => Err("its type is not a name or an object".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn metadata(json: &str) -> Result<ComponentMetadata, MetadataError> {
        ComponentMetadata::parse([json.as_bytes()])
    }

    fn one_type(ty: &str) -> Result<ConfigType, MetadataError> {
        let parsed = metadata(&format!(
            r#"{{"aw":2,"config":[{{"key":"k","doc":"D.","type":{ty}}}]}}"#
        ))?;
        Ok(parsed.config.unwrap().remove(0).ty)
    }

    fn table(pairs: &[(&str, Shape)]) -> Shape {
        Shape::Table(
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect(),
        )
    }

    fn string(text: &str) -> Shape {
        Shape::String(text.to_string())
    }

    fn secret(var: &str, format: Option<&str>) -> Shape {
        Shape::Secret {
            var: var.to_string(),
            format: format.map(str::to_string),
        }
    }

    fn check(ty: &ConfigType, shape: &Shape) -> Result<(), (String, ConfigProblem)> {
        check_value(ty, shape, &ConfigPath::key("k"), false).map_err(|(path, problem)| (path.to_string(), problem))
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
        assert_eq!(config[0].ty, ConfigType::List(Box::new(ConfigType::String)));
        assert_eq!(config[0].ty.described(), "a list of strings");
        assert_eq!(config[1].ty, ConfigType::Secret, "legacy `secret: true`");
        assert_eq!(config[1].example(), r#"{ env = "NAME" }"#);
        assert_eq!(config[2].ty.described(), r#"one of "deny", "client""#);
        assert_eq!(config[3].default_text().as_deref(), Some("aw/<version>"));
        assert_eq!(metadata(r#"{"config":[]}"#).unwrap().config, Some(Vec::new()));
        assert_eq!(metadata(r#"{"settings":[]}"#).unwrap().config, None);
    }

    #[test]
    fn the_whole_grammar_is_read_in_versions_1_and_2() {
        let example = r#"{"aw":2,"config":[
 {"key":"api_key","doc":"The API key, from a secret.","type":"secret","required":true},
 {"key":"allow","doc":"Tools that run without asking.","type":{"list":"string"},"default":[]},
 {"key":"headers","doc":"Headers by host.","type":{"map":{"map":"secret"}},"default":{}},
 {"key":"prices","doc":"Prices per model.","type":{"map":{"table":[
   {"key":"input","doc":"Dollars per million input tokens.","type":"float","required":true},
   {"key":"cache-read","doc":"Dollars per million tokens read from the cache.","type":"float"}]}},"default":{}},
 {"key":"mcpServers","doc":"Servers by name.","type":{"map":{"any":{"secrets":true}}},"default":{}},
 {"key":"plugin","doc":"Set by aw.","type":"any","hidden":true}]}"#;
        for version in ["2", "1"] {
            let text = example.replace(r#""aw":2"#, &format!(r#""aw":{version}"#));
            let config = metadata(&text).unwrap().config.unwrap();
            let types: Vec<&ConfigType> = config.iter().map(|decl| &decl.ty).collect();
            assert_eq!(*types[0], ConfigType::Secret);
            assert_eq!(
                *types[2],
                ConfigType::Map(Box::new(ConfigType::Map(Box::new(ConfigType::Secret))))
            );
            assert_eq!(
                types[2].described(),
                r#"a table of names to a table of names to a string or a secret { env = "NAME" }"#
            );
            let ConfigType::Map(price) = types[3] else { panic!() };
            assert_eq!(price.described(), "a table of `input` and `cache-read`");
            assert_eq!(price.example(), "{ input = 1.0 }");
            assert_eq!(*types[4], ConfigType::Map(Box::new(ConfigType::Any { secrets: true })));
            assert_eq!(*types[5], ConfigType::Any { secrets: false });
            assert!(config[5].hidden);
            let positions: Vec<String> = config
                .iter()
                .flat_map(|decl| decl.ty.secret_positions(&ConfigPath::key(&decl.key)))
                .collect();
            assert_eq!(positions, ["api_key", "headers.*.*", "mcpServers.*.**"]);
            assert!(types[0].takes_secrets() && types[2].takes_secrets() && types[4].takes_secrets());
            assert!(!types[1].takes_secrets() && !types[3].takes_secrets() && !types[5].takes_secrets());
        }
        assert_eq!(one_type(r#""json""#).unwrap(), ConfigType::Any { secrets: false });
        assert_eq!(
            one_type(r#"{"any":{"secrets":false}}"#).unwrap(),
            ConfigType::Any { secrets: false }
        );
        assert_eq!(
            one_type(r#"{"list":{"table":[{"key":"a b","doc":"D.","type":"secret"}]}}"#)
                .unwrap_err()
                .to_string(),
            "its `aw:metadata` config key `k` is invalid: its key `k[*].?`: its key must be a bare TOML key: letters, digits, `-` and `_`"
                .replace("`k[*].?`", "`k[*].\"a b\"`")
        );
    }

    #[test]
    fn a_type_is_written_as_it_is_declared() {
        for ty in [
            r#""string""#,
            r#""bool""#,
            r#""int""#,
            r#""float""#,
            r#""secret""#,
            r#""any""#,
            r#"{"any":{"secrets":true}}"#,
            r#"{"enum":["a","b"]}"#,
            r#"{"list":"string"}"#,
            r#"{"map":{"map":"secret"}}"#,
            r#"{"table":[{"key":"in","doc":"D.","type":"float","required":true},{"key":"n","doc":"D.","type":"int","default":1},{"key":"d","doc":"D.","type":"string","default_doc":"worked out"}]}"#,
        ] {
            let written: Json = serde_json::from_str(ty).unwrap();
            assert_eq!(one_type(ty).unwrap().declared(), written);
        }
        assert_eq!(one_type(r#""strings""#).unwrap().declared(), json!({"list": "string"}));
    }

    #[test]
    fn words_and_examples_for_every_type() {
        let list = |ty| ConfigType::List(Box::new(ty));
        let cases = [
            (ConfigType::String, "a string", "\"…\""),
            (ConfigType::Bool, "true or false", "true"),
            (ConfigType::Int, "a whole number", "1"),
            (ConfigType::Float, "a number", "1.0"),
            (
                ConfigType::Secret,
                "a string or a secret { env = \"NAME\" }",
                "{ env = \"NAME\" }",
            ),
            (
                ConfigType::Enum(vec!["a".into(), "b".into()]),
                "one of \"a\", \"b\"",
                "\"a\"",
            ),
            (list(ConfigType::String), "a list of strings", "[\"…\"]"),
            (list(ConfigType::Int), "a list of whole numbers", "[1]"),
            (list(ConfigType::Float), "a list of numbers", "[1.0]"),
            (list(ConfigType::Bool), "a list of true or false values", "[true]"),
            (
                list(ConfigType::Secret),
                "a list of strings or secrets",
                "[{ env = \"NAME\" }]",
            ),
            (
                list(ConfigType::Enum(vec!["x".into()])),
                "a list, each item one of \"x\"",
                "[\"x\"]",
            ),
            (
                ConfigType::Map(Box::new(ConfigType::Int)),
                "a table of names to a whole number",
                "{ name = 1 }",
            ),
            (ConfigType::Table(Vec::new()), "an empty table", "{}"),
            (
                ConfigType::Any { secrets: false },
                "any value, as its description says",
                "{ … }",
            ),
            (
                ConfigType::Any { secrets: true },
                "any value, as its description says, with secrets { env = \"NAME\" } anywhere in it",
                "{ … }",
            ),
        ];
        for (ty, described, example) in cases {
            assert_eq!(ty.described(), described);
            assert_eq!(ty.example(), example, "{described}");
        }
        let key = |name: &str, required| ConfigKeyDecl {
            key: name.to_string(),
            doc: "D.".into(),
            ty: ConfigType::Int,
            default: None,
            default_doc: None,
            required,
            hidden: false,
        };
        let one = ConfigType::Table(vec![key("a", false)]);
        assert_eq!(one.described(), "a table of `a`");
        assert_eq!(one.example(), "{ a = 1 }");
        let three = ConfigType::Table(vec![key("a", true), key("b", false), key("c d", true)]);
        assert_eq!(three.described(), "a table of `a`, `b` and `c d`");
        assert_eq!(three.example(), "{ a = 1, \"c d\" = 1 }");
    }

    #[test]
    fn invalid_declarations_say_why() {
        let cases = [
            (r#"{"key":"a b","doc":"D.","type":"string"}"#, "bare TOML key"),
            (r#"{"key":"a","doc":" ","type":"string"}"#, "doc is empty"),
            (r#"{"key":"a","doc":"D.","type":"list"}"#, "is not `string`"),
            (r#"{"key":"a","doc":"D.","type":{"enum":[]}}"#, "lists no values"),
            (r#"{"key":"a","doc":"D.","type":{"enum":["x","x"]}}"#, "lists `x` twice"),
            (
                r#"{"key":"a","doc":"D.","type":"int","default":"x"}"#,
                "is not a whole number",
            ),
            (
                r#"{"key":"a","doc":"D.","type":"int","default":1,"required":true}"#,
                "no default",
            ),
            (
                r#"{"key":"a","doc":"D.","type":"int","default":1,"default_doc":"x"}"#,
                "both",
            ),
            (
                r#"{"key":"a","doc":"D.","type":"int","secret":true}"#,
                "a secret is a string",
            ),
            (
                r#"{"key":"a","doc":"D.","type":"secret","secret":true}"#,
                "a secret is a string",
            ),
            (r#"{"key":"a","doc":"D.","type":"int","extra":1}"#, "unknown field"),
            (
                r#"{"key":"a","doc":"D.","type":{"list":"string","map":"int"}}"#,
                "exactly one",
            ),
            (r#"{"key":"a","doc":"D.","type":{}}"#, "exactly one"),
            (r#"{"key":"a","doc":"D.","type":{"tuple":"int"}}"#, "is not one of"),
            (r#"{"key":"a","doc":"D.","type":{"any":{}}}"#, "only `secrets`"),
            (
                r#"{"key":"a","doc":"D.","type":{"any":{"secrets":true,"x":1}}}"#,
                "only `secrets`",
            ),
            (r#"{"key":"a","doc":"D.","type":{"any":true}}"#, "only `secrets`"),
            (r#"{"key":"a","doc":"D.","type":"any","default":null}"#, "default null"),
            (
                r#"{"key":"a","doc":"D.","type":"secret","default":{"env":"X"}}"#,
                "is not a string or a secret",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"list":"int"},"default":[1,"x"]}"#,
                "is not a list of whole numbers",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"map":"int"},"default":{"x":"y"}}"#,
                "is not a table of names",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"table":[{"key":"b","doc":"D.","type":"int"}]},"default":{"c":1}}"#,
                "is not a table of `b`",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"table":[{"key":"b","doc":"D.","type":"int","hidden":true}]}}"#,
                "its key `a.b`: only a top-level key is hidden",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"table":[{"key":"b","doc":"D.","type":"string","secret":true}]}}"#,
                "its key `a.b`: a secret is a string",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"map":{"table":[{"key":"b","doc":"D.","type":"int"},{"key":"b","doc":"D.","type":"int"}]}}}"#,
                "its key `a.*.b`: it is declared twice",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"table":[{"key":"b","doc":"","type":"int"}]}}"#,
                "its key `a.b`: its doc is empty",
            ),
            (
                r#"{"key":"a","doc":"D.","type":{"table":[{"key":"b","doc":"D.","type":"int","more":1}]}}"#,
                "its key `a.b`: unknown field `more`",
            ),
            (
                r#"{"key":"a","doc":"D.","required":"yes","type":"int"}"#,
                "`required` is not true or false",
            ),
            (r#"{"key":"a","doc":"D."}"#, "no `type`"),
        ];
        for (key, reason) in cases {
            let error = metadata(&format!(r#"{{"config":[{key}]}}"#)).unwrap_err();
            assert!(error.to_string().contains(reason), "{key}: {error}");
            assert!(matches!(error, MetadataError::InvalidConfigKey { .. }), "{error:?}");
        }
        let twice = metadata(
            r#"{"config":[{"key":"a","doc":"D.","type":"int"}]}{"config":[{"key":"a","doc":"D.","type":"int"}]}"#,
        )
        .unwrap_err();
        assert!(twice.to_string().contains("declared twice"), "{twice}");
    }

    #[test]
    fn types_nest_at_most_16_levels() {
        let nest = |levels: usize| {
            let mut ty = "\"int\"".to_string();
            for _ in 1..levels {
                ty = format!(r#"{{"list":{ty}}}"#);
            }
            ty
        };
        assert!(one_type(&nest(16)).is_ok());
        let error = one_type(&nest(17)).unwrap_err();
        assert!(error.to_string().contains("nests more than 16 levels"), "{error}");
    }

    #[test]
    fn defaults_are_checked_at_every_depth() {
        let ty = r#"{"map":{"table":[{"key":"input","doc":"D.","type":"float","required":true},{"key":"tags","doc":"D.","type":{"list":"string"},"default":[]}]}}"#;
        let ok = format!(
            r#"{{"config":[{{"key":"p","doc":"D.","type":{ty},"default":{{"m":{{"input":1,"tags":["a"]}}}}}}]}}"#
        );
        assert!(metadata(&ok).is_ok());
        let bad = ok.replace(r#"["a"]"#, "[1]");
        assert!(metadata(&bad).unwrap_err().to_string().contains("its default"));
        let secret = r#"{"config":[{"key":"s","doc":"D.","type":"secret","default":"literal"}]}"#;
        assert!(metadata(secret).is_ok(), "a literal default");
    }

    #[test]
    fn scalars_and_enums() {
        assert_eq!(check(&ConfigType::String, &string("x")), Ok(()));
        assert_eq!(check(&ConfigType::Float, &Shape::Int), Ok(()));
        assert_eq!(check(&ConfigType::Int, &Shape::Int), Ok(()));
        assert_eq!(check(&ConfigType::Bool, &Shape::Bool), Ok(()));
        let (path, problem) = check(&ConfigType::Int, &Shape::Float).unwrap_err();
        assert_eq!(path, "k");
        assert!(
            matches!(
                problem,
                ConfigProblem::Type {
                    found: "a number with a fraction",
                    ..
                }
            ),
            "{problem:?}"
        );
        let one_of = ConfigType::Enum(vec!["a".into()]);
        assert!(matches!(
            check(&one_of, &string("b")),
            Err((_, ConfigProblem::NotOneOf { .. }))
        ));
        assert!(matches!(
            check(&one_of, &Shape::Int),
            Err((_, ConfigProblem::Type { .. }))
        ));
    }

    #[test]
    fn lists_maps_and_tables_report_the_full_path() {
        let fields = ConfigType::List(Box::new(ConfigType::Enum(vec!["tokens".into(), "cost".into()])));
        let (path, problem) = check(&fields, &Shape::List(vec![string("tokens"), string("price")])).unwrap_err();
        assert_eq!(path, "k[1]");
        assert!(matches!(problem, ConfigProblem::NotOneOf { .. }));
        assert_eq!(
            problem.fix(&ConfigPath::key("k").item(1)),
            "write each item as \"tokens\". `k`: "
        );

        let windows = ConfigType::Map(Box::new(ConfigType::Int));
        assert_eq!(check(&windows, &table(&[])), Ok(()), "an empty map");
        let (path, _) = check(&windows, &table(&[("claude", Shape::Int), ("gpt.5", string("x"))])).unwrap_err();
        assert_eq!(path, "k.\"gpt.5\"");

        let decl = |key: &str, ty: ConfigType, required: bool| ConfigKeyDecl {
            key: key.into(),
            doc: format!("{key} doc."),
            ty,
            default: None,
            default_doc: None,
            required,
            hidden: false,
        };
        let price = ConfigType::Map(Box::new(ConfigType::Table(vec![
            decl("input", ConfigType::Float, true),
            decl("cache-read", ConfigType::Float, false),
        ])));
        let (path, problem) = check(
            &price,
            &table(&[("m", table(&[("input", Shape::Int), ("output", Shape::Int)]))]),
        )
        .unwrap_err();
        assert_eq!(path, "k.m.output");
        assert_eq!(
            problem,
            ConfigProblem::Unknown {
                declared: vec!["input".into(), "cache-read".into()]
            }
        );
        let at = ConfigPath::key("prices").child("m").child("output");
        assert_eq!(
            problem.sentence("usage", &at),
            "hook `usage`'s config `prices.m` has an unknown key `output`"
        );
        assert_eq!(problem.fix(&at), "use one of: input, cache-read");

        let (path, problem) = check(&price, &table(&[("m", table(&[("cache-read", Shape::Int)]))])).unwrap_err();
        assert_eq!(path, "k.m.input");
        let at = ConfigPath::key("prices").child("m").child("input");
        assert_eq!(
            problem.sentence("usage", &at),
            "hook `usage`'s config `prices.m` needs key `input`"
        );
        assert_eq!(
            problem.fix(&at),
            "write it as `prices.m.input = 1.0`. `prices`: input doc."
        );

        let (path, problem) = check(&price, &table(&[("m", table(&[("input", string("cheap"))]))])).unwrap_err();
        assert_eq!(path, "k.m.input");
        assert_eq!(
            problem.sentence("usage", &ConfigPath::key("prices").child("m").child("input")),
            "hook `usage`'s config `prices.m.input` must be a number, not a string"
        );
        let (_, problem) = check(&price, &Shape::List(Vec::new())).unwrap_err();
        assert!(matches!(problem, ConfigProblem::Type { found: "a list", .. }));

        let closed_empty = ConfigType::Table(Vec::new());
        let (_, problem) = check(&closed_empty, &table(&[("x", Shape::Int)])).unwrap_err();
        let at = ConfigPath::key("k").child("x");
        assert_eq!(problem.fix(&at), "remove `x`: `k` takes no keys");
    }

    #[test]
    fn references_at_secret_positions() {
        let headers = ConfigType::Map(Box::new(ConfigType::Map(Box::new(ConfigType::Secret))));
        let host = |value: Shape| table(&[("api.github.com", table(&[("Authorization", value)]))]);
        assert_eq!(check(&headers, &host(secret("GH", None))), Ok(()));
        assert_eq!(check(&headers, &host(secret("GH", Some("Bearer {}")))), Ok(()));
        assert_eq!(check(&headers, &host(string("literal"))), Ok(()));
        assert_eq!(
            check(&ConfigType::Secret, &secret("KEY", None)),
            Ok(()),
            "api_key stays valid"
        );

        let malformed = |value: Shape| match check(&headers, &host(value)) {
            Err((path, ConfigProblem::MalformedSecret { reason })) => {
                assert_eq!(path, r#"k."api.github.com".Authorization"#);
                reason
            }
            other => panic!("{other:?}"),
        };
        let prefix = malformed(table(&[("env", string("GH")), ("prefix", string("Bearer "))]));
        assert_eq!(prefix, MalformedReason::ExtraKeys(vec!["prefix".into()]));
        assert_eq!(prefix.reason(), "it has the unknown key `prefix`");
        let more = malformed(table(&[
            ("env", string("GH")),
            ("format", string("{}")),
            ("b", Shape::Int),
            ("a", Shape::Int),
        ]));
        assert_eq!(more, MalformedReason::ExtraKeys(vec!["a".into(), "b".into()]));
        assert_eq!(more.reason(), "it has the unknown keys `a`, `b`");
        assert_eq!(
            malformed(table(&[("Env", string("GH"))])),
            MalformedReason::NotAReference
        );
        assert_eq!(malformed(table(&[("env", Shape::Int)])), MalformedReason::EnvNotAString);
        assert_eq!(
            malformed(table(&[("env", string("GH")), ("format", Shape::Int)])),
            MalformedReason::FormatNotAString
        );
        let (_, problem) = check(
            &headers,
            &host(table(&[("env", string("GH")), ("prefix", string("x"))])),
        )
        .unwrap_err();
        let at = ConfigPath::key("headers")
            .child("api.github.com")
            .child("Authorization");
        assert_eq!(
            problem.sentence("fetch", &at),
            "hook `fetch`'s config `headers.\"api.github.com\".Authorization` is not a valid secret reference: it has the unknown key `prefix`"
        );
        assert_eq!(problem.fix(&at), SECRET_FIX);
    }

    #[test]
    fn references_elsewhere_are_refused() {
        for ty in [
            ConfigType::String,
            ConfigType::Map(Box::new(ConfigType::String)),
            ConfigType::Table(Vec::new()),
            ConfigType::List(Box::new(ConfigType::String)),
            ConfigType::Any { secrets: false },
        ] {
            let (path, problem) = check(&ty, &secret("X", None)).unwrap_err();
            assert_eq!(path, "k");
            assert!(
                matches!(problem, ConfigProblem::SecretNotAllowed { ref var, .. } if var == "X"),
                "{ty:?}"
            );
        }
        let (path, problem) = check(
            &ConfigType::Map(Box::new(ConfigType::String)),
            &table(&[("x", secret("X", Some("Bearer {}")))]),
        )
        .unwrap_err();
        assert_eq!(path, "k.x");
        let at = ConfigPath::key("k").child("x");
        assert_eq!(
            problem.sentence("h", &at),
            "hook `h`'s config `k.x` reads $X, and `k.x` takes no secret"
        );
        assert_eq!(
            problem.fix(&at),
            "write a literal value (a string): the hook's component takes no secrets in its config"
        );
        let listed = ConfigProblem::SecretNotAllowed {
            var: "X".into(),
            takes: ConfigType::String,
            secret_positions: vec!["api_key".into(), "headers.*.*".into()],
        };
        assert_eq!(
            listed.fix(&at),
            "write a literal value (a string), or put the secret where the component takes one: api_key, headers.*.*"
        );
    }

    #[test]
    fn any_with_secrets_takes_references_anywhere_but_not_near_misses() {
        let mcp = ConfigType::Map(Box::new(ConfigType::Any { secrets: true }));
        let server = table(&[(
            "github",
            table(&[
                ("command", string("npx")),
                ("args", Shape::List(vec![string("-y"), secret("A", None)])),
                ("headers", table(&[("Authorization", secret("GH", Some("Bearer {}")))])),
                ("env", table(&[("TOKEN", secret("GH", None))])),
            ]),
        )]);
        assert_eq!(check(&mcp, &server), Ok(()));
        let near = table(&[(
            "github",
            table(&[("headers", table(&[("env", string("GH")), ("prefix", string("x"))]))]),
        )]);
        let (path, problem) = check(&mcp, &near).unwrap_err();
        assert_eq!(path, "k.github.headers");
        assert!(matches!(problem, ConfigProblem::MalformedSecret { .. }));
        // Without `secrets`, a near-miss is literal data and a reference is refused.
        let plain = ConfigType::Any { secrets: false };
        assert_eq!(
            check(&plain, &table(&[("env", string("X")), ("other", Shape::Int)])),
            Ok(())
        );
        assert!(matches!(
            check(&plain, &table(&[("a", secret("X", None))])),
            Err((_, ConfigProblem::SecretNotAllowed { .. }))
        ));
    }

    #[test]
    fn opaque_secret_positions_refuse_misspelled_and_non_string_variables() {
        let ty = ConfigType::Any { secrets: true };
        for value in [
            table(&[("Env", string("KEY"))]),
            table(&[("env", Shape::Int)]),
            table(&[("env", Shape::Bool), ("format", string("{}"))]),
        ] {
            assert!(matches!(
                check(&ty, &value),
                Err((_, ConfigProblem::MalformedSecret { .. }))
            ));
        }
        // MCP's environment dictionary is data, not a reference.
        assert_eq!(
            check(&ty, &table(&[("env", table(&[("TOKEN", secret("KEY", None))]))])),
            Ok(())
        );
    }

    #[test]
    fn table_defaults_must_include_required_members() {
        let text = r#"{"aw":2,"config":[{"key":"k","doc":"D.","type":{"table":[{"key":"needed","doc":"D.","type":"int","required":true}]},"default":{}}]}"#;
        assert!(matches!(metadata(text), Err(MetadataError::InvalidConfigKey { .. })));
    }

    #[test]
    fn nested_entries_refuse_top_level_fields_even_when_false() {
        for field in ["hidden", "secret"] {
            let text = format!(
                r#"{{"aw":2,"config":[{{"key":"k","doc":"D.","type":{{"table":[{{"key":"n","doc":"D.","type":"string","{field}":false}}]}}}}]}}"#
            );
            assert!(matches!(metadata(&text), Err(MetadataError::InvalidConfigKey { .. })));
        }
    }

    #[test]
    fn free_form_maps_take_reserved_looking_keys() {
        let map = ConfigType::Map(Box::new(ConfigType::String));
        assert_eq!(
            check(&map, &table(&[("env", string("a")), ("format", string("b"))])),
            Ok(())
        );
        assert_eq!(check(&map, &table(&[])), Ok(()));
        // An exact reference shape is a reference, refused at a map of strings.
        assert!(matches!(
            check(&map, &secret("X", None)),
            Err((_, ConfigProblem::SecretNotAllowed { .. }))
        ));
    }

    #[test]
    fn top_level_problems_keep_their_wording() {
        let at = ConfigPath::key("shell");
        let problem = ConfigProblem::Type {
            takes: ConfigType::List(Box::new(ConfigType::String)),
            found: "a string",
            doc: "The shell.".into(),
            example: "[\"sh\", \"-c\"]".into(),
        };
        assert_eq!(
            problem.sentence("t", &at),
            "hook `t`'s config `shell` must be a list of strings, not a string"
        );
        assert_eq!(
            problem.fix(&at),
            "write it as `shell = [\"sh\", \"-c\"]`. `shell`: The shell."
        );
        let unknown = ConfigProblem::Unknown { declared: Vec::new() };
        assert_eq!(unknown.sentence("t", &at), "hook `t` has no config key `shell`");
        assert_eq!(unknown.fix(&at), "remove `shell`: the hook's component reads no config");
        let missing = ConfigProblem::Missing {
            takes: ConfigType::Secret,
            doc: "The key.".into(),
            example: "{ env = \"NAME\" }".into(),
        };
        assert_eq!(missing.sentence("t", &at), "hook `t` needs config `shell`");
        let _ = BTreeMap::<String, String>::new();
    }
}
