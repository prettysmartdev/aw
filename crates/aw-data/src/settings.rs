//! Settings: typed config keys a component declares in its `aw:metadata`,
//! which flags (`--model`) and run-time commands (`/model`, `/set`) change.
//!
//! A setting is a config key and nothing more: it never touches a hook's
//! permissions, limits, `uses`, kinds, source or name, so no setting can
//! widen a grant. Flag and run-time values are literals: a value that reads
//! like a secret reference, `{ env = "NAME" }`, is refused, so a secret
//! never moves into a hook that was not given it.
//!
//! A setting's value comes from, lowest first: its declared default, the
//! manifest's `config`, a flag, and a change made while the session runs
//! (the [`Runtime`](crate::layers::LayerKind::Runtime) layer, held in memory
//! and never written back).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::config::{ConfigPath, ResolvedConfig, Shape};
use crate::config_keys::{ConfigProblem, ConfigType, check_value};
use crate::manifest::{Alias, AliasTarget, Exposure, HookKind, ManifestError, StackName, validate_name};
use crate::metadata::{ComponentMetadata, MetadataError};
use crate::resolve::ResolvedManifest;
use crate::setup::line;

/// One setting a component declares.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingDecl {
    /// The config key it sets, such as `model`.
    pub key: String,
    /// One line saying what it is, for help.
    pub doc: String,
    /// The values it takes.
    pub ty: SettingType,
    /// Its value when the manifest's config does not set it.
    pub default: Option<Json>,
    /// The flag that sets it, without `--`, if any.
    pub flag: Option<String>,
    /// Whether it may change while a session runs.
    pub runtime: bool,
    /// The slash command that changes it, without `/`, if any; only a
    /// run-time setting has one.
    pub command: Option<String>,
    /// What a picker offers for it.
    pub values: Option<SettingValues>,
    /// Whether it holds a secret, which is never a flag, a command or
    /// changed at run time.
    pub secret: bool,
}

/// The values a setting takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingType {
    /// Any text.
    String,
    /// `true` or `false`.
    Bool,
    /// A whole number.
    Int,
    /// A number.
    Float,
    /// One of a fixed set of words.
    Enum(Vec<String>),
    /// Any JSON value.
    Json,
}

/// What a picker offers for a setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingValues {
    /// These values.
    Static(Vec<String>),
    /// The models the hook's own `model.models()` lists, else the models
    /// its setup presets suggest.
    Models,
}

/// The longest flag or command name a setting may have.
const MAX_NAME: usize = 40;

/// Checks a flag name: lowercase letters and digits in words joined by `-`,
/// starting with a letter, such as `model` or `reasoning-effort`.
pub fn validate_flag_name(name: &str) -> Result<(), String> {
    let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= MAX_NAME
        && name
            .split('-')
            .all(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    if valid {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a flag name: use lowercase letters and digits in words joined by `-`, starting with a letter"
        ))
    }
}

/// Checks a command name: lowercase letters, digits, `-` and `_`, starting
/// with a letter, without the `/`.
pub fn validate_command_name(name: &str) -> Result<(), String> {
    if name.starts_with(|c: char| c.is_ascii_lowercase()) && name.len() <= MAX_NAME && validate_name(name).is_ok() {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a command name: use lowercase letters, digits, `-` and `_`, starting with a letter, without the `/`"
        ))
    }
}

#[derive(Deserialize)]
pub(crate) struct RawSetting {
    key: String,
    doc: String,
    #[serde(rename = "type")]
    ty: RawType,
    #[serde(default)]
    default: Option<Json>,
    #[serde(default)]
    flag: Option<RawName>,
    #[serde(default)]
    runtime: bool,
    #[serde(default)]
    command: Option<RawName>,
    #[serde(default)]
    values: Option<RawValues>,
    #[serde(default)]
    secret: bool,
}

/// `"flag": "model"`, `"flag": true` for the key's own name, or `false`.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawName {
    On(bool),
    Name(String),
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

#[derive(Deserialize)]
#[serde(untagged)]
enum RawValues {
    Source(String),
    List(Vec<String>),
}

impl RawSetting {
    pub(crate) fn validate(self) -> Result<SettingDecl, MetadataError> {
        let key = self.key.clone();
        let invalid = |reason: String| MetadataError::InvalidSetting {
            key: key.clone(),
            reason,
        };
        validate_name(&self.key)
            .map_err(|_| invalid("its key must be a config key: lowercase letters, digits, `-` and `_`".to_string()))?;
        line(&self.doc, "its doc").map_err(invalid)?;
        let ty = match self.ty {
            RawType::Name(name) => match name.as_str() {
                "string" => SettingType::String,
                "bool" => SettingType::Bool,
                "int" => SettingType::Int,
                "float" => SettingType::Float,
                "json" => SettingType::Json,
                other => {
                    return Err(invalid(format!(
                        "type `{other}` is not one of string, bool, int, float, json or {{\"enum\": [...]}}"
                    )));
                }
            },
            RawType::Enum { values } => {
                if values.is_empty() {
                    return Err(invalid("its enum lists no values".to_string()));
                }
                let mut seen = BTreeSet::new();
                for value in &values {
                    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
                        return Err(invalid(format!(
                            "enum value `{}` must be one word",
                            value.escape_debug()
                        )));
                    }
                    if !seen.insert(value) {
                        return Err(invalid(format!("enum value `{value}` is listed twice")));
                    }
                }
                SettingType::Enum(values)
            }
        };
        if let Some(default) = &self.default {
            ty.check(default)
                .map_err(|expected| invalid(format!("its default is not {expected}")))?;
        }
        let name = |raw: Option<RawName>, derived: String| match raw {
            None | Some(RawName::On(false)) => None,
            Some(RawName::On(true)) => Some(derived),
            Some(RawName::Name(name)) => Some(name),
        };
        let flag = name(self.flag, self.key.replace('_', "-"));
        if let Some(flag) = &flag {
            validate_flag_name(flag).map_err(invalid)?;
        }
        let command = name(self.command, self.key.clone());
        if let Some(command) = &command {
            validate_command_name(command).map_err(invalid)?;
            if !self.runtime {
                return Err(invalid(format!(
                    "it has command `/{command}` but is not `runtime`; a command changes a setting while the session runs"
                )));
            }
        }
        if self.secret && (flag.is_some() || command.is_some() || self.runtime) {
            return Err(invalid(
                "it holds a secret, which is never a flag, a command or changed at run time".to_string(),
            ));
        }
        let values = match self.values {
            None => None,
            Some(RawValues::Source(source)) if source == "models" => Some(SettingValues::Models),
            Some(RawValues::Source(other)) => {
                return Err(invalid(format!("values `{other}` must be a list or \"models\"")));
            }
            Some(RawValues::List(list)) => {
                if list.is_empty() {
                    return Err(invalid("its values list is empty".to_string()));
                }
                for value in &list {
                    line(value, "a value").map_err(invalid)?;
                }
                Some(SettingValues::Static(list))
            }
        };
        Ok(SettingDecl {
            key: self.key,
            doc: self.doc,
            ty,
            default: self.default,
            flag,
            runtime: self.runtime,
            command,
            values,
            secret: self.secret,
        })
    }
}

impl SettingType {
    /// The type as a component's `aw:metadata` writes it, such as
    /// `{"enum": ["low", "high"]}`.
    pub fn declared(&self) -> Json {
        match self {
            SettingType::String => json!("string"),
            SettingType::Bool => json!("bool"),
            SettingType::Int => json!("int"),
            SettingType::Float => json!("float"),
            SettingType::Enum(values) => json!({ "enum": values }),
            SettingType::Json => json!("json"),
        }
    }

    /// What the type is, for messages: `a whole number`.
    pub fn expected(&self) -> String {
        match self {
            SettingType::String => "text".to_string(),
            SettingType::Bool => "`true` or `false`".to_string(),
            SettingType::Int => "a whole number".to_string(),
            SettingType::Float => "a number".to_string(),
            SettingType::Enum(values) => format!("one of {}", values.join(", ")),
            SettingType::Json => "a JSON value".to_string(),
        }
    }

    /// The choices of an enum.
    pub fn choices(&self) -> &[String] {
        match self {
            SettingType::Enum(values) => values,
            _ => &[],
        }
    }

    /// Whether `value` is of this type; else what was expected.
    pub fn check(&self, value: &Json) -> Result<(), String> {
        let fits = match (self, value) {
            (SettingType::String, Json::String(_))
            | (SettingType::Bool, Json::Bool(_))
            | (SettingType::Float, Json::Number(_))
            | (SettingType::Json, _) => true,
            (SettingType::Int, Json::Number(number)) => number.is_i64() || number.is_u64(),
            (SettingType::Enum(values), Json::String(text)) => values.contains(text),
            _ => false,
        };
        if fits { Ok(()) } else { Err(self.expected()) }
    }

    /// Reads a value typed on the command line or in the chat.
    pub fn parse(&self, text: &str) -> Result<Json, String> {
        let trimmed = text.trim();
        let value = match self {
            SettingType::String => Some(Json::String(text.to_string())),
            SettingType::Bool => match trimmed {
                "true" => Some(Json::Bool(true)),
                "false" => Some(Json::Bool(false)),
                _ => None,
            },
            SettingType::Int => trimmed.parse::<i64>().ok().map(Json::from),
            SettingType::Float => trimmed
                .parse::<f64>()
                .ok()
                .filter(|number| number.is_finite())
                .map(Json::from),
            SettingType::Enum(values) => values
                .iter()
                .find(|value| *value == trimmed)
                .map(|value| Json::String(value.clone())),
            SettingType::Json => serde_json::from_str(trimmed).ok(),
        };
        value.ok_or_else(|| self.expected())
    }
}

/// A value as `wasi:config` passes it: a string as it is, anything else as
/// JSON.
pub fn encode(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Whether `text` reads like a secret reference, `{ env = "NAME" }`, in TOML
/// or JSON, at any depth: flag and run-time values are literals only.
pub fn is_reference(text: &str) -> bool {
    fn json_has_env(value: &Json) -> bool {
        match value {
            Json::Object(map) => map.contains_key("env") || map.values().any(json_has_env),
            Json::Array(items) => items.iter().any(json_has_env),
            _ => false,
        }
    }
    fn toml_has_env(value: &toml::Value) -> bool {
        match value {
            toml::Value::Table(table) => table.contains_key("env") || table.values().any(toml_has_env),
            toml::Value::Array(items) => items.iter().any(toml_has_env),
            _ => false,
        }
    }
    let trimmed = text.trim();
    // Parse keys before testing their spelling: JSON and TOML both allow
    // escapes, including `"\u0065nv"` for `"env"`.
    if !(trimmed.contains('{') || trimmed.contains('[')) {
        return false;
    }
    if let Ok(json) = serde_json::from_str::<Json>(trimmed)
        && json_has_env(&json)
    {
        return true;
    }
    if let Ok(table) = toml::from_str::<toml::Table>(&format!("v = {trimmed}"))
        && table.values().any(toml_has_env)
    {
        return true;
    }
    // Anything shaped like a table naming `env`, even if it does not parse.
    trimmed.starts_with('{') && trimmed.contains("env")
}

/// Where a setting's current value comes from, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SettingLayer {
    /// The component's declared default.
    Default,
    /// The manifest's `config`.
    Config,
    /// A flag.
    Flag,
    /// A change made while the session runs.
    Runtime,
}

impl fmt::Display for SettingLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SettingLayer::Default => "default",
            SettingLayer::Config => "manifest",
            SettingLayer::Flag => "flag",
            SettingLayer::Runtime => "set",
        })
    }
}

/// A setting's value now, for listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentValue {
    /// The value as `wasi:config` passes it, or `<secret>`.
    pub text: String,
    /// Where it comes from.
    pub layer: SettingLayer,
}

/// A flag or run-time value a setting refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingError {
    /// No setting has this name.
    #[error("no setting is named `{name}`")]
    Unknown {
        /// The name as typed.
        name: String,
        /// The settings that may change now, as `hook.key`.
        known: Vec<String>,
    },
    /// The value is not of the setting's type.
    #[error("setting `{setting}` cannot be `{value}`: it takes {expected}")]
    InvalidValue {
        /// The setting, as `hook.key`.
        setting: String,
        /// The value as given.
        value: String,
        /// What it takes.
        expected: String,
    },
    /// The value reads like a secret reference.
    #[error("setting `{setting}` takes a literal value, not a reference such as `{{ env = \"NAME\" }}`")]
    Reference {
        /// The setting, as `hook.key`.
        setting: String,
    },
    /// The setting may not change while the session runs.
    #[error("setting `{setting}` cannot change while the session runs: {reason}")]
    Locked {
        /// The setting, as `hook.key`.
        setting: String,
        /// Why.
        reason: String,
    },
}

/// One declared setting of one hook, with its exposure and values.
#[derive(Debug, Clone)]
pub struct Setting {
    /// The hook it belongs to.
    pub hook: String,
    /// What the component declares.
    pub decl: SettingDecl,
    /// The flag that sets it, after the manifest and aliases.
    pub flag: Option<String>,
    /// The command that changes it, after the manifest and aliases.
    pub command: Option<String>,
    /// Whether it may change while the session runs, after the manifest.
    pub runtime: bool,
    /// The models the hook's setup presets suggest for it, the picker's
    /// fallback for `values = "models"`.
    pub suggested: Vec<String>,
    /// The type of the config key it sets, when the component declares
    /// one: every value is checked against it.
    takes: Option<crate::config_keys::ConfigType>,
    flag_value: Option<Json>,
    runtime_value: Option<Json>,
}

impl Setting {
    /// Its name: `hook.key`.
    pub fn name(&self) -> String {
        format!("{}.{}", self.hook, self.decl.key)
    }

    /// The type of the config key it sets, when the component declares
    /// one.
    pub fn takes(&self) -> Option<&crate::config_keys::ConfigType> {
        self.takes.as_ref()
    }

    /// The choices a picker offers, without asking the hook: an enum's
    /// values, a static list, or the suggested models.
    pub fn static_choices(&self) -> Vec<String> {
        match (&self.decl.values, &self.decl.ty) {
            (Some(SettingValues::Static(values)), _) => values.clone(),
            (Some(SettingValues::Models), _) => self.suggested.clone(),
            (None, SettingType::Enum(values)) => values.clone(),
            (None, SettingType::Bool) => vec!["true".to_string(), "false".to_string()],
            (None, _) => Vec::new(),
        }
    }
}

/// The flags and commands the host keeps for itself, which no setting may
/// take.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reserved {
    /// Flag names, without `--`.
    pub flags: Vec<String>,
    /// Command names, without `/`.
    pub commands: Vec<String>,
}

/// Every setting of a session: what each hook declares, how the manifest
/// exposes it, which flag and command reach it, and its values.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    entries: Vec<Setting>,
    flags: BTreeMap<String, usize>,
    commands: BTreeMap<String, usize>,
    command_aliases: BTreeMap<String, (String, String)>,
    base: BTreeMap<String, ResolvedConfig>,
}

/// Who claims a flag or command name, for collisions.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Claim {
    Setting(usize),
    InputCommand(String),
}

impl Settings {
    /// The settings of `manifest`, whose kinds are bound, from each hook's
    /// metadata as `metadata` gives it. The manifest's `settings.<key>`
    /// entries rename, hide or lock what a component declares;
    /// `[aw.aliases]` picks the setting or command a shared name reaches.
    /// Two hooks claiming a flag or command without an alias, a name the
    /// host keeps (`reserved`), and an alias or override naming nothing are
    /// errors.
    ///
    /// Each hook's config is checked first against the config keys its
    /// component declares ([`crate::check_config`]), so a session or a
    /// reload never starts a hook its config cannot work for.
    pub fn build<'a>(
        manifest: &ResolvedManifest,
        metadata: impl Fn(&str) -> Option<&'a ComponentMetadata>,
        reserved: &Reserved,
    ) -> Result<Self, ManifestError> {
        let mut settings = Settings::default();
        let mut flag_claims: BTreeMap<String, Vec<Claim>> = BTreeMap::new();
        let mut command_claims: BTreeMap<String, Vec<Claim>> = BTreeMap::new();
        for hook in manifest.hooks() {
            let declared = metadata(&hook.name);
            if let Some(declared) = declared {
                crate::check_config(hook, declared)?;
            }
            let decls = declared
                .map(|metadata| metadata.settings.as_slice())
                .unwrap_or_default();
            for (key, change) in &hook.settings {
                let Some(decl) = decls.iter().find(|decl| &decl.key == key) else {
                    return Err(ManifestError::UnknownSetting {
                        hook: hook.name.clone(),
                        key: key.clone(),
                        declared: decls.iter().map(|decl| decl.key.clone()).collect(),
                        location: Box::new(change.location.clone()),
                    });
                };
                let widens = |what: &str| ManifestError::SettingWidened {
                    hook: hook.name.clone(),
                    key: key.clone(),
                    what: what.to_string(),
                    location: Box::new(change.location.clone()),
                };
                if change.runtime == Some(true) && !decl.runtime {
                    return Err(widens("change while the session runs"));
                }
                if decl.secret
                    && (matches!(change.flag, Some(Exposure::Shown | Exposure::Named(_)))
                        || matches!(change.command, Some(Exposure::Shown | Exposure::Named(_))))
                {
                    return Err(widens("be a flag or command, because it holds a secret"));
                }
            }
            // A hook in a named stack, such as a summariser's model, serves
            // other hooks, not the user: its settings claim no flag or
            // command name unless the manifest gives it one, so it never
            // collides with the main stack's. `/set` still reaches it.
            let serves_hooks = hook.stack != StackName::main();
            for decl in decls {
                let change = hook.settings.get(&decl.key);
                let pick = |exposure: Option<&Exposure>, declared: &Option<String>, derived: String| match exposure {
                    None if serves_hooks => None,
                    None => declared.clone(),
                    Some(Exposure::Hidden) => None,
                    Some(Exposure::Shown) => declared.clone().or(Some(derived)),
                    Some(Exposure::Named(name)) => Some(name.clone()),
                };
                let flag = pick(
                    change.and_then(|change| change.flag.as_ref()),
                    &decl.flag,
                    decl.key.replace('_', "-"),
                );
                let runtime = decl.runtime && change.and_then(|change| change.runtime) != Some(false);
                let command = pick(
                    change.and_then(|change| change.command.as_ref()),
                    &decl.command,
                    decl.key.clone(),
                )
                .filter(|_| runtime);
                let suggested = declared
                    .map(|metadata| {
                        let mut models: Vec<String> = Vec::new();
                        for preset in metadata.setup.iter().filter(|preset| preset.model == decl.key) {
                            for model in &preset.models {
                                if !models.contains(model) {
                                    models.push(model.clone());
                                }
                            }
                        }
                        models
                    })
                    .unwrap_or_default();
                let index = settings.entries.len();
                if let Some(flag) = &flag {
                    flag_claims.entry(flag.clone()).or_default().push(Claim::Setting(index));
                }
                if let Some(command) = &command {
                    command_claims
                        .entry(command.clone())
                        .or_default()
                        .push(Claim::Setting(index));
                }
                settings.entries.push(Setting {
                    hook: hook.name.clone(),
                    decl: decl.clone(),
                    flag,
                    command,
                    runtime,
                    suggested,
                    takes: declared
                        .and_then(|metadata| metadata.config.as_ref())
                        .and_then(|config| config.iter().find(|key| key.key == decl.key))
                        .map(|key| key.ty.clone()),
                    flag_value: None,
                    runtime_value: None,
                });
            }
            if !decls.is_empty() {
                settings.base.insert(hook.name.clone(), hook.config.clone());
            }
            if hook.joins(HookKind::Input) && hook.stack == crate::StackName::main() {
                for command in declared
                    .map(|metadata| metadata.commands.as_slice())
                    .unwrap_or_default()
                {
                    command_claims
                        .entry(command.name.clone())
                        .or_default()
                        .push(Claim::InputCommand(hook.name.clone()));
                }
            }
        }
        for alias in manifest.aliases() {
            settings.alias(alias, manifest, &mut flag_claims, &mut command_claims, reserved)?;
        }
        for (name, claims) in &flag_claims {
            settings.claim(name, claims, "flag", &reserved.flags, manifest)?;
        }
        for (name, claims) in &command_claims {
            settings.claim(name, claims, "command", &reserved.commands, manifest)?;
        }
        // A setting keeps only the names that reach it.
        let flags = settings.flags.clone();
        let commands = settings.commands.clone();
        for (index, setting) in settings.entries.iter_mut().enumerate() {
            setting.flag = flags
                .iter()
                .find(|(_, target)| **target == index)
                .map(|(name, _)| name.clone());
            setting.command = commands
                .iter()
                .find(|(_, target)| **target == index)
                .map(|(name, _)| name.clone());
        }
        Ok(settings)
    }

    /// Applies one `[aw.aliases]` entry: its name reaches its target, and
    /// every other claim on the name is dropped.
    fn alias(
        &mut self,
        alias: &Alias,
        manifest: &ResolvedManifest,
        flag_claims: &mut BTreeMap<String, Vec<Claim>>,
        command_claims: &mut BTreeMap<String, Vec<Claim>>,
        reserved: &Reserved,
    ) -> Result<(), ManifestError> {
        let invalid = |reason: String| ManifestError::InvalidAlias {
            name: alias.name.clone(),
            reason,
            location: alias.location.clone(),
        };
        if reserved.flags.contains(&alias.name) || reserved.commands.contains(&alias.name) {
            return Err(ManifestError::ShadowsBuiltin {
                kind: if reserved.flags.contains(&alias.name) {
                    "flag"
                } else {
                    "command"
                },
                name: alias.name.clone(),
                owner: format!("alias `{}`", alias.name),
                location: Some(Box::new(alias.location.clone())),
            });
        }
        match &alias.target {
            AliasTarget::Setting { hook, key } => {
                if manifest.hook(hook).is_none() {
                    return Err(invalid(format!("no hook is named `{hook}`")));
                }
                let Some(index) = self
                    .entries
                    .iter()
                    .position(|setting| &setting.hook == hook && &setting.decl.key == key)
                else {
                    return Err(invalid(format!("hook `{hook}` declares no setting `{key}`")));
                };
                let setting = &self.entries[index];
                let flag_hidden = manifest
                    .hook(hook)
                    .and_then(|resolved| resolved.settings.get(key))
                    .is_some_and(|change| change.flag == Some(Exposure::Hidden));
                let reaches_flag = !flag_hidden && !setting.decl.secret;
                let reaches_command = setting.runtime;
                if !reaches_flag && !reaches_command {
                    return Err(invalid(format!(
                        "setting `{hook}.{key}` has no flag and cannot change while the session runs, so nothing reaches it"
                    )));
                }
                if reaches_flag {
                    flag_claims.remove(&alias.name);
                    self.flags.insert(alias.name.clone(), index);
                }
                if reaches_command {
                    command_claims.remove(&alias.name);
                    self.commands.insert(alias.name.clone(), index);
                }
            }
            AliasTarget::Command { hook, command } => {
                if manifest.hook(hook).is_none() {
                    return Err(invalid(format!("no hook is named `{hook}`")));
                }
                command_claims.remove(&alias.name);
                self.command_aliases
                    .insert(alias.name.clone(), (hook.clone(), command.clone()));
            }
        }
        Ok(())
    }

    /// Settles the claims on one flag or command name that no alias took.
    fn claim(
        &mut self,
        name: &str,
        claims: &[Claim],
        kind: &'static str,
        reserved: &[String],
        manifest: &ResolvedManifest,
    ) -> Result<(), ManifestError> {
        let owner = |claim: &Claim| match claim {
            Claim::Setting(index) => format!("setting `{}`", self.entries[*index].name()),
            Claim::InputCommand(hook) => format!("hook `{hook}`'s own command"),
        };
        let location = |claim: &Claim| {
            let hook = match claim {
                Claim::Setting(index) => &self.entries[*index].hook,
                Claim::InputCommand(hook) => hook,
            };
            let resolved = manifest.hook(hook)?;
            match claim {
                Claim::Setting(index) => resolved
                    .settings
                    .get(&self.entries[*index].decl.key)
                    .map(|change| change.location.clone())
                    .or_else(|| resolved.location().cloned()),
                Claim::InputCommand(_) => resolved.location().cloned(),
            }
        };
        let settings: Vec<&Claim> = claims
            .iter()
            .filter(|claim| matches!(claim, Claim::Setting(_)))
            .collect();
        if reserved.iter().any(|known| known == name) {
            if let Some(claim) = settings.first() {
                return Err(ManifestError::ShadowsBuiltin {
                    kind,
                    name: name.to_string(),
                    owner: owner(claim),
                    location: location(claim).map(Box::new),
                });
            }
            return Ok(());
        }
        match claims {
            [] => Ok(()),
            [Claim::Setting(index)] => {
                match kind {
                    "flag" => self.flags.insert(name.to_string(), *index),
                    _ => self.commands.insert(name.to_string(), *index),
                };
                Ok(())
            }
            [Claim::InputCommand(_)] => Ok(()),
            [first, second, ..] => Err(ManifestError::SettingCollision {
                kind,
                name: name.to_string(),
                first: owner(first),
                second: owner(second),
                target: match second {
                    Claim::Setting(index) => self.entries[*index].name(),
                    Claim::InputCommand(hook) => format!("{hook}:{name}"),
                }
                .into(),
                location: location(second).or_else(|| location(first)).map(Box::new),
            }),
        }
    }

    /// Every setting, in manifest order.
    pub fn all(&self) -> &[Setting] {
        &self.entries
    }

    /// Whether no hook declares a setting.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The settings that have a flag, by flag name.
    pub fn flags(&self) -> impl Iterator<Item = (&str, &Setting)> {
        self.flags
            .iter()
            .map(|(name, index)| (name.as_str(), &self.entries[*index]))
    }

    /// The settings that have a command, by command name.
    pub fn commands(&self) -> impl Iterator<Item = (&str, &Setting)> {
        self.commands
            .iter()
            .map(|(name, index)| (name.as_str(), &self.entries[*index]))
    }

    /// The setting `--name` sets.
    pub fn by_flag(&self, name: &str) -> Option<&Setting> {
        self.flags.get(name).map(|index| &self.entries[*index])
    }

    /// The setting `/name` changes.
    pub fn by_command(&self, name: &str) -> Option<&Setting> {
        self.commands.get(name).map(|index| &self.entries[*index])
    }

    /// The hook command `/name` reaches through `[aw.aliases]`.
    pub fn command_alias(&self, name: &str) -> Option<(&str, &str)> {
        self.command_aliases
            .get(name)
            .map(|(hook, command)| (hook.as_str(), command.as_str()))
    }

    /// Every name `[aw.aliases]` gives a hook command.
    pub fn command_aliases(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.command_aliases
            .iter()
            .map(|(name, (hook, command))| (name.as_str(), hook.as_str(), command.as_str()))
    }

    /// The setting `name` names: `hook.key`, or a key only one hook
    /// declares.
    pub fn named(&self, name: &str) -> Option<&Setting> {
        self.position(name).map(|index| &self.entries[index])
    }

    fn position(&self, name: &str) -> Option<usize> {
        if let Some((hook, key)) = name.rsplit_once('.') {
            return self
                .entries
                .iter()
                .position(|setting| setting.hook == hook && setting.decl.key == key);
        }
        let mut matching = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, setting)| setting.decl.key == name);
        match (matching.next(), matching.next()) {
            (Some((index, _)), None) => Some(index),
            _ => None,
        }
    }

    /// Sets the value of the setting `--flag` sets, from its text.
    pub fn set_flag(&mut self, flag: &str, text: &str) -> Result<(), SettingError> {
        let index = self.flags.get(flag).copied().ok_or_else(|| SettingError::Unknown {
            name: format!("--{flag}"),
            known: self.flags.keys().map(|name| format!("--{name}")).collect(),
        })?;
        let value = self.parse(index, text)?;
        self.entries[index].flag_value = Some(value);
        Ok(())
    }

    /// Changes setting `name` (`hook.key`, or a key only one hook declares)
    /// for the rest of the session. Returns the hook whose config changed,
    /// or none when the value is the one it already had.
    pub fn set_runtime(&mut self, name: &str, text: &str) -> Result<Option<String>, SettingError> {
        let index = self.position(name).ok_or_else(|| SettingError::Unknown {
            name: name.to_string(),
            known: self.runtime_names(),
        })?;
        let setting = &self.entries[index];
        if !setting.runtime {
            let reason = if setting.decl.runtime {
                "the manifest locks it with `runtime = false`"
            } else {
                "its component does not allow it"
            };
            return Err(SettingError::Locked {
                setting: setting.name(),
                reason: reason.to_string(),
            });
        }
        let value = self.parse(index, text)?;
        let before = self.config_for(&self.entries[index].hook);
        self.entries[index].runtime_value = Some(value);
        let hook = self.entries[index].hook.clone();
        let after = self.config_for(&hook);
        Ok((before != after).then_some(hook))
    }

    /// Keeps the run-time values `from` holds for settings this one has
    /// too, as a reload does for hooks that are still there: same hook and
    /// key, still `runtime`, and the value still of its type. Others are
    /// dropped.
    pub fn keep_runtime(&mut self, from: &Settings) {
        for setting in self.entries.iter_mut().filter(|setting| setting.runtime) {
            let kept = from
                .entries
                .iter()
                .find(|old| old.hook == setting.hook && old.decl.key == setting.decl.key)
                .and_then(|old| old.runtime_value.clone())
                .filter(|value| {
                    setting.decl.ty.check(value).is_ok()
                        && setting
                            .takes
                            .as_ref()
                            .is_none_or(|takes| check_literal(takes, &setting.decl.key, value).is_ok())
                });
            if kept.is_some() {
                setting.runtime_value = kept;
            }
        }
    }

    /// Restores the runtime values of a hook whose new instance could
    /// not start. Both snapshots belong to the same manifest.
    pub fn restore_runtime(&mut self, hook: &str, from: &Settings) {
        for setting in self.entries.iter_mut().filter(|s| s.hook == hook && s.runtime) {
            setting.runtime_value = from.named(&setting.name()).and_then(|old| old.runtime_value.clone());
        }
    }

    /// The settings that may change while the session runs, as `hook.key`.
    pub fn runtime_names(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|setting| setting.runtime)
            .map(Setting::name)
            .collect()
    }

    fn parse(&self, index: usize, text: &str) -> Result<Json, SettingError> {
        let setting = &self.entries[index];
        if is_reference(text) {
            return Err(SettingError::Reference {
                setting: setting.name(),
            });
        }
        let invalid = |expected: String| SettingError::InvalidValue {
            setting: setting.name(),
            value: text.trim().to_string(),
            expected,
        };
        let value = setting.decl.ty.parse(text).map_err(invalid)?;
        if let Some(takes) = &setting.takes {
            check_literal(takes, &setting.decl.key, &value).map_err(invalid)?;
        }
        Ok(value)
    }

    /// The value of setting `hook.key` now, and where it comes from.
    pub fn current(&self, setting: &Setting) -> Option<CurrentValue> {
        if let Some(value) = &setting.runtime_value {
            return Some(CurrentValue {
                text: encode(value),
                layer: SettingLayer::Runtime,
            });
        }
        if let Some(value) = &setting.flag_value {
            return Some(CurrentValue {
                text: encode(value),
                layer: SettingLayer::Flag,
            });
        }
        let base = self.base.get(&setting.hook);
        if let Some(base) = base
            && base.contains(&setting.decl.key)
        {
            // A secret's value is not shown, set or not.
            let text = match base.get(&setting.decl.key) {
                Some(text) if !base.is_secret(&setting.decl.key) => text.to_string(),
                _ => "<secret>".to_string(),
            };
            return Some(CurrentValue {
                text,
                layer: SettingLayer::Config,
            });
        }
        setting.decl.default.as_ref().map(|value| CurrentValue {
            text: encode(value),
            layer: SettingLayer::Default,
        })
    }

    /// The config hook `hook` runs with: its manifest config, with each
    /// declared default the config leaves out, then flags, then run-time
    /// changes. None for a hook that declares no settings, whose config is
    /// the manifest's.
    pub fn config_for(&self, hook: &str) -> Option<ResolvedConfig> {
        let mut config = self.base.get(hook)?.clone();
        for setting in self.entries.iter().filter(|setting| setting.hook == hook) {
            let key = &setting.decl.key;
            let value = setting.runtime_value.as_ref().or(setting.flag_value.as_ref());
            match value {
                Some(value) => config.set(key, value.clone()),
                None if !config.contains(key) => {
                    if let Some(default) = &setting.decl.default {
                        config.set(key, default.clone());
                    }
                }
                None => {}
            }
        }
        Some(config)
    }

    /// The hooks that declare settings.
    pub fn hooks(&self) -> impl Iterator<Item = &str> {
        self.base.keys().map(String::as_str)
    }
}

/// Parses `settings` declarations, rejecting a key declared twice.
pub(crate) fn parse_settings(values: Vec<Json>, known: &mut Vec<SettingDecl>) -> Result<(), MetadataError> {
    for value in values {
        let key = value.get("key").and_then(Json::as_str).unwrap_or("?").to_string();
        let raw: RawSetting = serde_json::from_value(value).map_err(|error| MetadataError::InvalidSetting {
            key: key.clone(),
            reason: error.to_string(),
        })?;
        let decl = raw.validate()?;
        if known.iter().any(|other| other.key == decl.key) {
            return Err(MetadataError::InvalidSetting {
                key: decl.key,
                reason: "it is declared twice".to_string(),
            });
        }
        if let Some(flag) = &decl.flag
            && let Some(other) = known.iter().find(|other| other.flag.as_ref() == Some(flag))
        {
            return Err(MetadataError::InvalidSetting {
                key: decl.key.clone(),
                reason: format!("its flag `--{flag}` is also setting `{}`'s", other.key),
            });
        }
        if let Some(command) = &decl.command
            && let Some(other) = known.iter().find(|other| other.command.as_ref() == Some(command))
        {
            return Err(MetadataError::InvalidSetting {
                key: decl.key.clone(),
                reason: format!("its command `/{command}` is also setting `{}`'s", other.key),
            });
        }
        known.push(decl);
    }
    Ok(())
}

/// Checks a setting's literal `value` against the type of config key
/// `key`, as the manifest's config is checked; else what it takes, with the
/// path of the offending part when it is nested, read after "it takes":
/// ```fields[1]` as one of "tokens", "cache"``.
pub(crate) fn check_literal(takes: &ConfigType, key: &str, value: &Json) -> Result<(), String> {
    if value.is_null() {
        return Err(takes.described());
    }
    check_value(takes, &Shape::of_json(value), &ConfigPath::key(key), false).map_err(|(path, problem)| {
        if path.depth() == 1 {
            return takes.described();
        }
        let parent = path.parent().map(|parent| parent.to_string()).unwrap_or_default();
        match problem {
            ConfigProblem::Unknown { declared } => {
                format!("`{parent}` with only the keys {}", declared.join(", "))
            }
            ConfigProblem::Missing { .. } => format!("`{parent}` with key `{}`", path.last()),
            ConfigProblem::Type { takes, .. }
            | ConfigProblem::NotOneOf { takes, .. }
            | ConfigProblem::SecretNotAllowed { takes, .. } => format!("`{path}` as {}", takes.described()),
            ConfigProblem::MalformedSecret { .. } => format!("`{path}` as {}", ConfigType::Secret.described()),
        }
    })
}

/// Checks that each setting agrees with the config key it sets, when the
/// component declares both: their types agree, its default is a value of
/// the key's type, and the key takes no secret.
pub(crate) fn check_against_config(metadata: &ComponentMetadata) -> Result<(), MetadataError> {
    let Some(config) = &metadata.config else {
        return Ok(());
    };
    for setting in &metadata.settings {
        let invalid = |reason: String| MetadataError::InvalidSetting {
            key: setting.key.clone(),
            reason,
        };
        let Some(key) = config.iter().find(|key| key.key == setting.key) else {
            return Err(invalid("it names no declared config key".to_string()));
        };
        if key.ty.takes_secrets() {
            return Err(invalid(format!(
                "config key `{}` takes a secret, and a setting never holds one",
                key.key
            )));
        }
        let agrees = match (&setting.ty, &key.ty) {
            (SettingType::String, ConfigType::String)
            | (SettingType::Bool, ConfigType::Bool)
            | (SettingType::Int | SettingType::Float, ConfigType::Int | ConfigType::Float)
            | (SettingType::Enum(_), ConfigType::String)
            | (
                SettingType::Json,
                ConfigType::List(_) | ConfigType::Map(_) | ConfigType::Table(_) | ConfigType::Any { .. },
            ) => true,
            (SettingType::Enum(values), ConfigType::Enum(known)) => values == known,
            _ => false,
        };
        if !agrees {
            return Err(invalid(format!(
                "it is {}, and config key `{}` takes {}",
                setting.ty.expected(),
                key.key,
                key.ty.described()
            )));
        }
        if let Some(default) = &setting.default {
            check_literal(&key.ty, &key.key, default)
                .map_err(|expected| invalid(format!("its default is not {expected}")))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{AwHome, Defaults, Manifest, ProcessEnv, SourceFile};

    fn metadata(settings: &str) -> Result<ComponentMetadata, MetadataError> {
        ComponentMetadata::parse([format!(r#"{{"aw":1,"settings":{settings}}}"#).as_bytes()])
    }

    fn error(settings: &str) -> String {
        metadata(settings).unwrap_err().to_string()
    }

    const MODEL: &str = r#"{"key":"model","doc":"Model ID","type":"string","default":"m1","flag":"model","runtime":true,"command":"model","values":"models"}"#;
    const EFFORT: &str =
        r#"{"key":"effort","doc":"Effort","type":{"enum":["low","high"]},"flag":true,"runtime":true,"command":true}"#;

    #[test]
    fn declarations_parse_with_their_types_and_names() {
        let parsed = metadata(&format!("[{MODEL},{EFFORT}]")).unwrap();
        let model = &parsed.settings[0];
        assert_eq!(model.ty, SettingType::String);
        assert_eq!(model.default, Some(Json::from("m1")));
        assert_eq!(model.values, Some(SettingValues::Models));
        let effort = &parsed.settings[1];
        assert_eq!(effort.ty, SettingType::Enum(vec!["low".into(), "high".into()]));
        assert_eq!(effort.flag.as_deref(), Some("effort"));
        assert_eq!(effort.command.as_deref(), Some("effort"));
        let derived = metadata(r#"[{"key":"max_tokens","doc":"Most tokens","type":"int","flag":true}]"#).unwrap();
        assert_eq!(derived.settings[0].flag.as_deref(), Some("max-tokens"));
        assert!(!derived.settings[0].runtime);
    }

    #[test]
    fn invalid_declarations_say_why() {
        assert!(error(&format!("[{MODEL},{MODEL}]")).contains("setting `model` is invalid: it is declared twice"));
        assert!(error(r#"[{"key":"a","doc":"A","type":"text"}]"#).contains("type `text` is not one of"));
        assert!(error(r#"[{"key":"a","doc":"A","type":{"enum":[]}}]"#).contains("enum lists no values"));
        assert!(
            error(r#"[{"key":"a","doc":"A","type":"int","default":"x"}]"#).contains("default is not a whole number")
        );
        assert!(error(r#"[{"key":"a","doc":"A","type":"int","flag":"--a"}]"#).contains("is not a flag name"));
        assert!(error(r#"[{"key":"a","doc":"A","type":"int","flag":"Big"}]"#).contains("is not a flag name"));
        assert!(error(r#"[{"key":"A","doc":"A","type":"int"}]"#).contains("must be a config key"));
        assert!(error(r#"[{"key":"a","doc":"","type":"int"}]"#).contains("its doc is empty"));
        assert!(error(r#"[{"key":"a","doc":"A","type":"int","command":"a"}]"#).contains("is not `runtime`"));
        assert!(
            error(r#"[{"key":"k","doc":"K","type":"string","secret":true,"flag":true}]"#)
                .contains("holds a secret, which is never a flag")
        );
        assert!(
            error(r#"[{"key":"k","doc":"K","type":"string","secret":true,"runtime":true}]"#).contains("holds a secret")
        );
        assert!(error(r#"[{"key":"a","doc":"A","type":"int","values":"tools"}]"#).contains("must be a list or"));
        assert!(
            error(r#"[{"key":"a","doc":"A","type":"int","flag":"x"},{"key":"b","doc":"B","type":"int","flag":"x"}]"#)
                .contains("`--x` is also setting `a`'s")
        );
        assert!(error(r#"[{"doc":"A","type":"int"}]"#).contains("setting `?` is invalid"));
    }

    #[test]
    fn values_are_typed_and_literal() {
        let int = SettingType::Int;
        assert_eq!(int.parse(" 42 "), Ok(Json::from(42)));
        assert_eq!(int.parse("4.2"), Err("a whole number".into()));
        assert_eq!(SettingType::Bool.parse("true"), Ok(Json::Bool(true)));
        assert_eq!(SettingType::Float.parse("NaN"), Err("a number".into()));
        let effort = SettingType::Enum(vec!["low".into(), "high".into()]);
        assert_eq!(effort.parse("max"), Err("one of low, high".into()));
        assert_eq!(SettingType::Json.parse("[1, 2]"), Ok(serde_json::json!([1, 2])));
        assert_eq!(encode(&Json::from("text")), "text");
        assert_eq!(encode(&Json::from(3)), "3");

        for reference in [
            r#"{env="AWS_SECRET_ACCESS_KEY"}"#,
            r#"{ env = "X" }"#,
            r#"{"env":"X"}"#,
            r#"{"a":{"env":"X"}}"#,
            r#"[{ env = "X" }]"#,
            r#"{env=}"#,
        ] {
            assert!(is_reference(reference), "{reference}");
        }
        for literal in [
            "https://example.com/env",
            "environment",
            "{}",
            r#"{"a":1}"#,
            "claude-opus-5-5",
        ] {
            assert!(!is_reference(literal), "{literal}");
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
        env: ProcessEnv,
        home: AwHome,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env = ProcessEnv::new(dir.path()).with_var("AW_HOME", dir.path().join("home").to_str().unwrap());
            let home = AwHome::resolve(&env).unwrap();
            Self { dir, env, home }
        }

        fn manifest(&self, text: &str) -> Result<ResolvedManifest, ManifestError> {
            let text = format!("[aw]\nmanifest = 1\ndefaults = false\n{text}");
            let manifest = Manifest::parse(SourceFile::new(self.dir.path().join("aw.toml"), text))?;
            let mut resolved = ResolvedManifest::builder(manifest, &self.env, &self.home)
                .defaults(Defaults::default())
                .without_driver()
                .build()?;
            let kinds = resolved
                .hooks()
                .iter()
                .map(|hook| (hook.name.clone(), hook.declared_kinds.clone()))
                .collect();
            resolved.bind_kinds(&kinds)?;
            Ok(resolved)
        }
    }

    fn hook(name: &str, kind: &str, extra: &str) -> String {
        format!("[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = \"{name}.wasm\"\n{extra}\n")
    }

    fn reserved() -> Reserved {
        Reserved {
            flags: vec!["manifest".into(), "prompt".into()],
            commands: vec!["set".into()],
        }
    }

    fn build(
        f: &Fixture,
        text: &str,
        components: &[(&str, &ComponentMetadata)],
    ) -> Result<(ResolvedManifest, Settings), ManifestError> {
        let manifest = f.manifest(text)?;
        let by_hook: BTreeMap<&str, &ComponentMetadata> = components.iter().copied().collect();
        let settings = Settings::build(&manifest, |hook| by_hook.get(hook).copied(), &reserved())?;
        Ok((manifest, settings))
    }

    fn model_metadata() -> ComponentMetadata {
        ComponentMetadata::parse([format!(
            r#"{{"settings":[{MODEL},{EFFORT}],"setup":[{{"id":"p","label":"P","model":"model","models":["m1","m2"]}}]}}"#
        )
        .as_bytes()])
        .unwrap()
    }

    #[test]
    fn a_reload_keeps_run_time_values_of_hooks_still_there() {
        let f = Fixture::new();
        let meta = model_metadata();
        let (_, mut running) = build(&f, &hook("llm", "model", ""), &[("llm", &meta)]).unwrap();
        running.set_runtime("llm.model", "m4").unwrap();
        running.set_runtime("llm.effort", "high").unwrap();
        let (_, mut reloaded) = build(
            &f,
            &hook(
                "llm",
                "model",
                "config = { model = \"m2\" }\nsettings.effort = { runtime = false }",
            ),
            &[("llm", &meta)],
        )
        .unwrap();
        reloaded.keep_runtime(&running);
        let config = reloaded.config_for("llm").unwrap();
        assert_eq!(
            config.get("model"),
            Some("m4"),
            "a run-time value outranks the new config"
        );
        assert_eq!(config.get("effort"), None, "a setting the manifest now locks drops it");
        let (_, mut renamed) = build(&f, &hook("other", "model", ""), &[("other", &meta)]).unwrap();
        renamed.keep_runtime(&running);
        assert_eq!(renamed.config_for("other").unwrap().get("model"), Some("m1"));
    }

    #[test]
    fn values_layer_default_config_flag_then_runtime() {
        let f = Fixture::new();
        let meta = model_metadata();
        let (_, mut settings) = build(&f, &hook("llm", "model", ""), &[("llm", &meta)]).unwrap();
        let model = settings.named("llm.model").unwrap().clone();
        assert_eq!(model.suggested, ["m1", "m2"]);
        assert_eq!(settings.current(&model).unwrap().layer, SettingLayer::Default);
        assert_eq!(settings.config_for("llm").unwrap().get("model"), Some("m1"));
        assert_eq!(settings.config_for("llm").unwrap().get("effort"), None);

        let (_, mut configured) = build(
            &f,
            &hook("llm", "model", "config = { model = \"m2\" }"),
            &[("llm", &meta)],
        )
        .unwrap();
        let current = configured.current(configured.named("model").unwrap()).unwrap();
        assert_eq!((current.text.as_str(), current.layer), ("m2", SettingLayer::Config));
        configured.set_flag("model", "m3").unwrap();
        assert_eq!(configured.config_for("llm").unwrap().get("model"), Some("m3"));
        assert_eq!(configured.set_runtime("llm.model", "m4"), Ok(Some("llm".to_string())));
        assert_eq!(
            configured.set_runtime("model", "m4"),
            Ok(None),
            "no change, nothing to re-create"
        );
        let current = configured.current(configured.named("model").unwrap()).unwrap();
        assert_eq!((current.text.as_str(), current.layer), ("m4", SettingLayer::Runtime));
        assert_eq!(configured.config_for("llm").unwrap().get("model"), Some("m4"));

        settings.set_flag("effort", "high").unwrap();
        assert_eq!(settings.config_for("llm").unwrap().get("effort"), Some("high"));
        assert_eq!(settings.config_for("other"), None);
    }

    #[test]
    fn flag_and_runtime_values_are_checked() {
        let f = Fixture::new();
        let meta = model_metadata();
        let (_, mut settings) = build(&f, &hook("llm", "model", ""), &[("llm", &meta)]).unwrap();
        assert_eq!(
            settings.set_flag("effort", "max").unwrap_err().to_string(),
            "setting `llm.effort` cannot be `max`: it takes one of low, high"
        );
        assert_eq!(
            settings
                .set_runtime("llm.model", r#"{env="AWS_SECRET_ACCESS_KEY"}"#)
                .unwrap_err(),
            SettingError::Reference {
                setting: "llm.model".into()
            }
        );
        assert!(matches!(
            settings.set_runtime("llm.nope", "x"),
            Err(SettingError::Unknown { known, .. }) if known == ["llm.model", "llm.effort"]
        ));
        assert!(matches!(
            settings.set_flag("nope", "x"),
            Err(SettingError::Unknown { .. })
        ));
    }

    #[test]
    fn the_manifest_hides_renames_and_locks() {
        let f = Fixture::new();
        let meta = model_metadata();
        let text = hook(
            "llm",
            "model",
            "settings.model = { flag = false }\nsettings.effort = { runtime = false, flag = \"e\" }",
        );
        let (_, mut settings) = build(&f, &text, &[("llm", &meta)]).unwrap();
        assert!(settings.by_flag("model").is_none());
        assert_eq!(settings.by_flag("e").unwrap().decl.key, "effort");
        assert!(
            settings.by_command("effort").is_none(),
            "a locked setting has no command"
        );
        assert!(matches!(
            settings.set_runtime("llm.effort", "low"),
            Err(SettingError::Locked { .. })
        ));

        let widen = hook("llm", "model", "[hook.settings.max]\nruntime = true");
        let other =
            ComponentMetadata::parse([br#"{"settings":[{"key":"max","doc":"Max","type":"int"}]}"#.as_slice()]).unwrap();
        let error = build(&f, &widen, &[("llm", &other)]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "hook `llm`'s setting `max` cannot change while the session runs"
        );
        let unknown = hook("llm", "model", "settings.nope = { flag = false }");
        let error = build(&f, &unknown, &[("llm", &meta)]).unwrap_err();
        assert_eq!(error.to_string(), "hook `llm` has no setting `nope`");
        assert!(error.location().is_some());
    }

    #[test]
    fn collisions_are_errors_until_an_alias_picks_one() {
        let f = Fixture::new();
        let meta = model_metadata();
        let two = format!("{}{}", hook("a", "model", ""), hook("b", "model", ""));
        let error = build(&f, &two, &[("a", &meta), ("b", &meta)]).unwrap_err();
        assert!(matches!(error, ManifestError::SettingCollision { .. }), "{error:?}");
        assert_eq!(
            error.to_string(),
            "flag `effort` is claimed by both setting `a.effort` and setting `b.effort`"
        );

        let aliased = format!("[aw.aliases]\nmodel = \"b.model\"\neffort = \"a.effort\"\n{two}");
        let (_, settings) = build(&f, &aliased, &[("a", &meta), ("b", &meta)]).unwrap();
        assert_eq!(settings.by_flag("model").unwrap().hook, "b");
        assert_eq!(settings.by_command("model").unwrap().hook, "b");
        assert_eq!(settings.by_command("effort").unwrap().hook, "a");
        assert!(
            settings.named("a.model").unwrap().flag.is_none(),
            "the loser keeps no flag"
        );

        let bad = format!("[aw.aliases]\nmodel = \"c.model\"\n{two}");
        let error = build(&f, &bad, &[("a", &meta), ("b", &meta)]).unwrap_err();
        assert_eq!(error.to_string(), "alias `model` is invalid: no hook is named `c`");
        let bad = format!("[aw.aliases]\nmodel = \"a.nope\"\n{}", hook("a", "model", ""));
        let error = build(&f, &bad, &[("a", &meta)]).unwrap_err();
        assert!(error.to_string().contains("declares no setting `nope`"), "{error}");
        let command = format!("[aw.aliases]\nsquash = \"a:compact\"\n{}", hook("a", "model", ""));
        let (_, settings) = build(&f, &command, &[("a", &meta)]).unwrap();
        assert_eq!(settings.command_alias("squash"), Some(("a", "compact")));

        let side = format!(
            "{}{}",
            hook("a", "model", ""),
            hook("b", "model", "stack = \"summary\"")
        );
        let (_, settings) = build(&f, &side, &[("a", &meta), ("b", &meta)]).unwrap();
        assert_eq!(
            settings.by_flag("model").unwrap().hook,
            "a",
            "a named stack claims no names"
        );
        assert!(settings.named("b.model").unwrap().runtime, "/set still reaches it");
        let shown = format!(
            "{}{}",
            hook("a", "model", ""),
            hook(
                "b",
                "model",
                "stack = \"summary\"\nsettings.model = { flag = \"summary-model\" }"
            )
        );
        let (_, settings) = build(&f, &shown, &[("a", &meta), ("b", &meta)]).unwrap();
        assert_eq!(settings.by_flag("summary-model").unwrap().hook, "b");
    }

    #[test]
    fn built_in_flags_and_commands_cannot_be_shadowed() {
        let f = Fixture::new();
        let meta = ComponentMetadata::parse([
            br#"{"settings":[{"key":"prompt","doc":"P","type":"string","flag":true}]}"#.as_slice(),
        ])
        .unwrap();
        let error = build(&f, &hook("a", "model", ""), &[("a", &meta)]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "setting `a.prompt` takes flag `prompt`, which is aw's own"
        );
        let renamed = hook("a", "model", "settings.prompt = { flag = \"system-prompt\" }");
        let (_, settings) = build(&f, &renamed, &[("a", &meta)]).unwrap();
        assert!(settings.by_flag("system-prompt").is_some());
        let alias = format!("[aw.aliases]\nset = \"a.prompt\"\n{}", hook("a", "model", ""));
        assert!(matches!(
            build(&f, &alias, &[("a", &meta)]),
            Err(ManifestError::ShadowsBuiltin { .. })
        ));
    }

    #[test]
    fn input_commands_claim_their_names() {
        let f = Fixture::new();
        let input =
            ComponentMetadata::parse([br#"{"commands":[{"name":"help","summary":"Help"}]}"#.as_slice()]).unwrap();
        let meta = ComponentMetadata::parse([
            br#"{"settings":[{"key":"help","doc":"H","type":"bool","runtime":true,"command":true}]}"#.as_slice(),
        ])
        .unwrap();
        let text = format!("{}{}", hook("input", "input", ""), hook("a", "model", ""));
        let error = build(&f, &text, &[("input", &input), ("a", &meta)]).unwrap_err();
        assert!(
            error.to_string().starts_with("command `help` is claimed by both"),
            "{error}"
        );
    }

    #[test]
    fn the_driver_settings_change_through_set_and_declared_commands() {
        let f = Fixture::new();
        let meta = model_metadata();
        let (_, mut settings) = build(&f, &hook("loop", "driver", ""), &[("loop", &meta)]).unwrap();
        assert!(settings.by_command("model").is_some());
        assert_eq!(
            settings.set_runtime("loop.model", "m2").unwrap(),
            Some("loop".to_string())
        );
        // The manifest can rename the command or lock the setting.
        let named = hook("loop", "driver", "settings.model = { command = \"m\" }\n");
        let (_, settings_named) = build(&f, &named, &[("loop", &meta)]).unwrap();
        assert!(settings_named.by_command("m").is_some());
        let locked = hook("loop", "driver", "settings.model = { runtime = false }\n");
        let (_, mut settings_locked) = build(&f, &locked, &[("loop", &meta)]).unwrap();
        assert!(matches!(
            settings_locked.set_runtime("loop.model", "m2"),
            Err(SettingError::Locked { .. })
        ));
        assert!(
            settings.set_flag("model", "m2").is_ok(),
            "a flag applies before the session starts"
        );
    }

    #[test]
    fn secrets_are_never_shown_or_exposed() {
        let f = Fixture::new();
        let env = f.env.clone().with_var("KEY", "s3cret");
        let meta = ComponentMetadata::parse([
            br#"{"settings":[{"key":"api_key","doc":"Key","type":"string","secret":true},{"key":"base","doc":"B","type":"string","runtime":true}]}"#.as_slice(),
        ])
        .unwrap();
        let text = "[aw]\nmanifest = 1\ndefaults = false\n[[hook]]\nname = \"a\"\nkind = \"model\"\npath = \"a.wasm\"\nconfig = { api_key = { env = \"KEY\" }, base = { env = \"KEY\" } }\n";
        let manifest = Manifest::parse(SourceFile::new(f.dir.path().join("aw.toml"), text)).unwrap();
        let mut resolved = ResolvedManifest::builder(manifest, &env, &f.home)
            .defaults(Defaults::default())
            .without_driver()
            .build()
            .unwrap();
        resolved
            .bind_kinds(&[("a".to_string(), vec![HookKind::Model])].into_iter().collect())
            .unwrap();
        let settings = Settings::build(&resolved, |_| Some(&meta), &reserved()).unwrap();
        for setting in settings.all() {
            assert_eq!(settings.current(setting).unwrap().text, "<secret>");
        }
        let exposed = hook("a", "model", "settings.api_key = { flag = true }");
        let error = build(&f, &exposed, &[("a", &meta)]).unwrap_err();
        assert!(error.to_string().contains("because it holds a secret"), "{error}");
    }

    #[test]
    fn no_setting_operation_changes_a_grant() {
        let f = Fixture::new();
        let meta = model_metadata();
        let text = hook(
            "llm",
            "model",
            "permissions = { http = [\"api.example.com:443\"], env = [\"LANG\"], terminal = true }\nlimits = { memory_mb = 64 }",
        );
        let manifest = f.manifest(&text).unwrap();
        let before = manifest.hook("llm").unwrap().clone();
        let mut settings = Settings::build(&manifest, |_| Some(&meta), &reserved()).unwrap();
        // A deterministic walk over many flag and run-time operations,
        // valid and not, each followed by applying the settings.
        let values = [
            "m1",
            "high",
            "low",
            "{env=\"HOME\"}",
            "{\"env\":\"HOME\"}",
            "",
            "permissions",
            "[1]",
            "true",
        ];
        let names = ["llm.model", "llm.effort", "model", "effort", "llm.nope", "nope"];
        let mut seed: u64 = 17;
        for _ in 0..500 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let value = values[(seed >> 33) as usize % values.len()];
            let name = names[(seed >> 17) as usize % names.len()];
            if seed & 1 == 0 {
                let _ = settings.set_runtime(name, value);
            } else {
                let _ = settings.set_flag(name.rsplit('.').next().unwrap_or(name), value);
            }
            let mut applied = manifest.clone();
            applied.apply_settings(&settings);
            let after = applied.hook("llm").unwrap();
            assert_eq!(after.grants, before.grants);
            assert_eq!(after.limits, before.limits);
            assert_eq!(after.kinds, before.kinds);
            assert_eq!(after.source, before.source);
            assert_eq!(after.uses, before.uses);
            assert_eq!(after.name, before.name);
            for (key, value) in after.config.values().unwrap() {
                assert!(["model", "effort"].contains(&key.as_str()), "{key}");
                assert!(!is_reference(&value), "{value}");
            }
        }
    }

    fn shell_metadata() -> ComponentMetadata {
        ComponentMetadata::parse([concat!(
            r#"{"settings":[{"key":"model","doc":"Model ID","type":"string","flag":true}],"config":["#,
            r#"{"key":"program","doc":"The one program it runs.","type":"strings","default":[]},"#,
            r#"{"key":"timeout","doc":"Seconds.","type":"float","default":30},"#,
            r#"{"key":"verbose","doc":"Say more.","type":"bool","default":false},"#,
            r#"{"key":"count","doc":"How many.","type":"int","default":1},"#,
            r#"{"key":"who","doc":"Who answers.","type":{"enum":["deny","client"]},"default":"deny"},"#,
            r#"{"key":"api_key","doc":"The key.","type":"string","required":true,"secret":true},"#,
            r#"{"key":"model","doc":"Model ID","type":"string","required":true},"#,
            r#"{"key":"extra","doc":"Anything.","type":"json","default":{}},"#,
            r#"{"key":"plugin","doc":"Set by aw.","type":"string","default":"","hidden":true}"#,
            r#"]}"#
        )
        .as_bytes()])
        .unwrap()
    }

    fn config_error(config: &str) -> ManifestError {
        let f = Fixture::new();
        let shell = shell_metadata();
        let text = hook("shell", "tools", &format!("config = {{ {config} }}"));
        build(&f, &text, &[("shell", &shell)]).unwrap_err()
    }

    fn fix(error: &ManifestError) -> String {
        let ManifestError::InvalidConfig { problem, path, .. } = error else {
            panic!("{error:?}");
        };
        problem.fix(path)
    }

    const KEY: &str = "api_key = \"k\"";

    #[test]
    fn config_that_matches_the_declared_keys_is_accepted() {
        let f = Fixture::new();
        let shell = shell_metadata();
        let configs = [
            KEY.to_string(),
            format!("{KEY}, program = [\"cargo\"], timeout = 5, verbose = true, count = 3, who = \"client\""),
            format!("{KEY}, program = [], timeout = 2.5, extra = {{ a = [1, 2] }}, model = \"m\""),
            "api_key = \"inline\"".to_string(),
        ];
        for config in configs {
            let text = hook("shell", "tools", &format!("config = {{ {config} }}"));
            build(&f, &text, &[("shell", &shell)]).unwrap_or_else(|error| panic!("{config}: {error}"));
        }
        // A component that declares no keys is not checked.
        let open = ComponentMetadata::parse([br#"{"aw":1}"#.as_slice()]).unwrap();
        let text = hook("shell", "tools", "config = { anything = 1 }");
        build(&f, &text, &[("shell", &open)]).unwrap();
    }

    #[test]
    fn a_string_where_a_list_is_taken_is_refused_with_the_key_written_right() {
        let error = config_error(&format!("{KEY}, program = \"cargo\""));
        assert_eq!(
            error.to_string(),
            "hook `shell`'s config `program` must be a list of strings, not a string"
        );
        assert_eq!(
            fix(&error),
            "write it as `program = [\"…\"]`. `program`: The one program it runs."
        );
        assert!(error.location().is_some(), "points at the hook's config");
    }

    #[test]
    fn each_wrong_type_is_named() {
        let cases = [
            ("timeout = \"5\"", "`timeout` must be a number, not a string"),
            ("verbose = 1", "`verbose` must be true or false, not a whole number"),
            (
                "count = 1.5",
                "`count` must be a whole number, not a number with a fraction",
            ),
            ("program = [1]", "`program[0]` must be a string, not a whole number"),
            (
                "program = { a = 1 }",
                "`program` must be a list of strings, not a table",
            ),
            (
                "who = [\"deny\"]",
                "`who` must be one of \"deny\", \"client\", not a list",
            ),
        ];
        for (config, message) in cases {
            let error = config_error(&format!("{KEY}, {config}"));
            assert!(error.to_string().contains(message), "{config}: {error}");
        }
    }

    #[test]
    fn a_value_outside_one_of_is_refused() {
        let error = config_error(&format!("{KEY}, who = \"anyone\""));
        assert_eq!(
            error.to_string(),
            "hook `shell`'s config `who` must be one of \"deny\", \"client\""
        );
        assert!(
            fix(&error).starts_with("write it as `who = \"deny\"`"),
            "{}",
            fix(&error)
        );
    }

    #[test]
    fn an_unknown_key_lists_the_keys_but_not_hidden_ones() {
        let error = config_error(&format!("{KEY}, progam = [\"cargo\"]"));
        assert_eq!(error.to_string(), "hook `shell` has no config key `progam`");
        assert_eq!(
            fix(&error),
            "use one of: program, timeout, verbose, count, who, api_key, model, extra"
        );
        let f = Fixture::new();
        let none = ComponentMetadata::parse([br#"{"config":[]}"#.as_slice()]).unwrap();
        let text = hook("shell", "tools", "config = { a = 1 }");
        let error = build(&f, &text, &[("shell", &none)]).unwrap_err();
        assert_eq!(fix(&error), "remove `a`: the hook's component reads no config");
    }

    #[test]
    fn a_missing_required_key_is_refused_unless_a_flag_can_set_it() {
        let error = config_error("program = [\"cargo\"]");
        assert_eq!(error.to_string(), "hook `shell` needs config `api_key`");
        assert_eq!(
            fix(&error),
            "write it as `api_key = { env = \"NAME\" }`. `api_key`: The key."
        );
        // `model` is required too, but it is a setting, so a flag may supply it.
        assert!(!config_error("").to_string().contains("model"));
    }
    fn fetch_metadata() -> ComponentMetadata {
        ComponentMetadata::parse([concat!(
            r#"{"aw":2,"config":["#,
            r#"{"key":"api_key","doc":"The key.","type":"secret"},"#,
            r#"{"key":"allow","doc":"Patterns.","type":{"list":"string"},"default":[]},"#,
            r#"{"key":"headers","doc":"Headers by host.","type":{"map":{"map":"secret"}},"default":{}},"#,
            r#"{"key":"prices","doc":"Prices per model.","type":{"map":{"table":["#,
            r#"{"key":"input","doc":"Per million input tokens.","type":"float","required":true},"#,
            r#"{"key":"output","doc":"Per million output tokens.","type":"float","required":true}]}},"default":{}},"#,
            r#"{"key":"mcpServers","doc":"Servers.","type":{"map":{"any":{"secrets":true}}},"default":{}},"#,
            r#"{"key":"extra","doc":"Anything.","type":"json","default":{}}"#,
            r#"]}"#
        )
        .as_bytes()])
        .unwrap()
    }

    fn fetch_error(config: &str) -> ManifestError {
        let f = Fixture::new();
        let f = Fixture {
            env: f.env.clone().with_var("GH_TOKEN", "ghp_x").with_var("MCP", "m"),
            ..f
        };
        let text = hook("fetch", "tools", config);
        build(&f, &text, &[("fetch", &fetch_metadata())]).unwrap_err()
    }

    fn at(error: &ManifestError) -> (String, (usize, usize)) {
        let ManifestError::InvalidConfig { path, location, .. } = error else {
            panic!("{error:?}");
        };
        let location = location.as_deref().unwrap();
        (path.to_string(), (location.line, location.column))
    }

    #[test]
    fn the_work_items_manifest_is_refused_at_the_offending_key() {
        // aw.toml lines: 1-3 the [aw] header, 4-7 the hook, then the config:
        // `prefix` is at line 9, column 37.
        let error = fetch_error(concat!(
            "[hook.config.headers.\"api.github.com\"]\n",
            "Authorization = { env = \"GH_TOKEN\", prefix = \"Bearer \" }\n",
        ));
        assert_eq!(
            error.to_string(),
            "hook `fetch`'s config `headers.\"api.github.com\".Authorization` is not a valid secret reference: it has the unknown key `prefix`"
        );
        assert_eq!(fix(&error), crate::config_keys::SECRET_FIX);
        assert_eq!(
            at(&error),
            (r#"headers."api.github.com".Authorization"#.into(), (9, 37))
        );
    }

    #[test]
    fn nested_values_are_checked_and_located() {
        let f = Fixture::new();
        let f = Fixture {
            env: f.env.clone().with_var("GH_TOKEN", "ghp_x").with_var("MCP", "m"),
            ..f
        };
        let good = hook(
            "fetch",
            "tools",
            concat!(
                "config.api_key = { env = \"GH_TOKEN\" }\n",
                "config.allow = [\"a\"]\n",
                "config.headers = { \"api.github.com\" = { Authorization = { env = \"GH_TOKEN\", format = \"Bearer {}\" }, Accept = \"json\" }, empty = {} }\n",
                "config.prices = { m = { input = 1, output = 2.5 } }\n",
                "config.mcpServers = { gh = { command = \"x\", env = { TOKEN = { env = \"MCP\" } }, headers = { a = { env = \"MCP\", format = \"t {}\" } } } }\n",
                "config.extra = { env = \"literal\", other = 1 }\n",
            ),
        );
        build(&f, &good, &[("fetch", &fetch_metadata())]).unwrap();

        let error = fetch_error("config.allow = [\"a\", 2]\n");
        assert_eq!(
            error.to_string(),
            "hook `fetch`'s config `allow[1]` must be a string, not a whole number"
        );
        assert_eq!(fix(&error), "write each item as \"…\". `allow`: Patterns.");
        assert_eq!(at(&error), ("allow[1]".into(), (8, 22)));

        let error = fetch_error("config.prices = { m = { input = 1, outptu = 2 } }\n");
        assert_eq!(
            error.to_string(),
            "hook `fetch`'s config `prices.m` has an unknown key `outptu`"
        );
        assert_eq!(fix(&error), "use one of: input, output");
        assert_eq!(at(&error), ("prices.m.outptu".into(), (8, 36)));

        let error = fetch_error("config.prices = { m = { input = 1 } }\n");
        assert_eq!(error.to_string(), "hook `fetch`'s config `prices.m` needs key `output`");
        assert_eq!(
            fix(&error),
            "write it as `prices.m.output = 1.0`. `prices`: Per million output tokens."
        );
        assert_eq!(
            at(&error),
            ("prices.m.output".into(), (8, 23)),
            "the table that lacks it"
        );

        let error = fetch_error("config.allow = [{ env = \"GH_TOKEN\" }]\n");
        assert_eq!(
            error.to_string(),
            "hook `fetch`'s config `allow[0]` reads $GH_TOKEN, and `allow[0]` takes no secret"
        );
        assert_eq!(
            fix(&error),
            "write a literal value (a string), or put the secret where the component takes one: api_key, headers.*.*, mcpServers.*.**"
        );

        let error = fetch_error("config.extra = { a = { env = \"GH_TOKEN\" } }\n");
        assert!(
            matches!(&error, ManifestError::InvalidConfig { problem, .. } if matches!(**problem, crate::ConfigProblem::SecretNotAllowed { .. })),
            "{error:?}"
        );

        let error = fetch_error("config.mcpServers = { gh = { headers = { env = \"MCP\", prefix = \"x\" } } }\n");
        assert_eq!(at(&error).0, "mcpServers.gh.headers");

        let error = fetch_error("config.api_key = { Env = \"GH_TOKEN\" }\n");
        assert_eq!(
            error.to_string(),
            "hook `fetch`'s config `api_key` is not a valid secret reference: it is a table without `env`"
        );
    }

    #[test]
    fn a_component_without_declarations_still_refuses_near_misses() {
        let f = Fixture::new();
        let f = Fixture {
            env: f.env.clone().with_var("K", "k"),
            ..f
        };
        let open = ComponentMetadata::parse([br#"{"aw":1}"#.as_slice()]).unwrap();
        let fine = hook(
            "x",
            "tools",
            "config = { a = { b = [{ env = \"K\", format = \"Bearer {}\" }] }, c = 1 }",
        );
        build(&f, &fine, &[("x", &open)]).unwrap();
        let typo = hook(
            "x",
            "tools",
            "config = { a = { b = { env = \"K\", prefix = \"Bearer \" } } }",
        );
        let error = build(&f, &typo, &[("x", &open)]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "hook `x`'s config `a.b` is not a valid secret reference: it has the unknown key `prefix`"
        );
    }

    #[test]
    fn a_bad_format_or_name_is_located_before_the_variable_is_read() {
        let f = Fixture::new();
        let text = hook(
            "fetch",
            "tools",
            "config.headers.h.Authorization = { env = \"UNSET\", format = \"Bearer {}\\r\\nX: 1\" }\n",
        );
        let error = build(&f, &text, &[("fetch", &fetch_metadata())]).unwrap_err();
        let ManifestError::InvalidSecretFormat {
            path,
            problem,
            location,
            ..
        } = &error
        else {
            panic!("{error:?}");
        };
        assert_eq!(path.to_string(), "headers.h.Authorization");
        assert_eq!(*problem, crate::FormatProblem::ControlCharacter);
        let location = location.as_deref().unwrap();
        assert_eq!((location.line, location.column), (8, 60), "the format value");
        // With a good format, the unset variable is the error, at the reference.
        let text = hook(
            "fetch",
            "tools",
            "config.headers.h.Authorization = { env = \"UNSET\", format = \"Bearer {}\" }\n",
        );
        let error = build(&f, &text, &[("fetch", &fetch_metadata())]).unwrap_err();
        let ManifestError::MissingSecret { path, location, .. } = &error else {
            panic!("{error:?}");
        };
        assert_eq!(path.to_string(), "headers.h.Authorization");
        assert_eq!((location.line, location.column), (8, 34));
    }

    fn json_setting_metadata(config_type: &str) -> ComponentMetadata {
        ComponentMetadata::parse([format!(
            r#"{{"settings":[{{"key":"fields","doc":"Fields.","type":"json","flag":true,"runtime":true}}],"config":[{{"key":"fields","doc":"Fields.","type":{config_type}}}]}}"#
        )
        .as_bytes()])
        .unwrap()
    }

    #[test]
    fn retained_runtime_values_must_fit_the_reloaded_nested_schema() {
        let f = Fixture::new();
        let old = json_setting_metadata(r#"{"list":"string"}"#);
        let new = json_setting_metadata(r#"{"list":{"enum":["tokens"]}}"#);
        let text = hook("usage", "tools", "");
        for (value, kept) in [(r#"["cost"]"#, false), (r#"["tokens"]"#, true)] {
            let (_, mut running) = build(&f, &text, &[("usage", &old)]).unwrap();
            running.set_runtime("usage.fields", value).unwrap();
            let (_, mut reloaded) = build(&f, &text, &[("usage", &new)]).unwrap();
            reloaded.keep_runtime(&running);
            assert_eq!(
                reloaded.config_for("usage").unwrap().get("fields"),
                kept.then_some(value)
            );
        }
    }

    #[test]
    fn settings_cannot_bypass_closed_config_by_naming_undeclared_keys() {
        let text = r#"{"aw":2,"config":[],"settings":[{"key":"hidden","doc":"D.","type":"json","runtime":true}]}"#;
        assert!(matches!(
            ComponentMetadata::parse([text.as_bytes()]),
            Err(MetadataError::InvalidSetting { .. })
        ));
    }

    #[test]
    fn templates_stay_out_of_diagnostics_and_debug() {
        let f = Fixture::new();
        let f = Fixture {
            env: f.env.clone().with_var("GH_TOKEN", "resolved-secret-marker"),
            ..f
        };
        for (value, valid) in [
            (r#"{ env = "GH_TOKEN", format = "private-template-marker {}" }"#, true),
            (r#"{ env = "UNSET", format = "private-template-marker {}" }"#, false),
            (
                r#"{ env = "GH_TOKEN", format = "private-template-marker {wrong}" }"#,
                false,
            ),
            (
                r#"{ env = "GH_TOKEN", format = "private-template-marker {}", extra = 1 }"#,
                false,
            ),
            (r#"{ env = "GH_TOKEN", format = "private-template-marker {}" "#, false),
        ] {
            let text = hook("fetch", "tools", &format!("config.headers.h.Authorization = {value}"));
            let result = build(&f, &text, &[("fetch", &fetch_metadata())]);
            assert_eq!(result.is_ok(), valid);
            assert!(!format!("{result:?}").contains("private-template-marker"));
            assert!(!format!("{result:?}").contains("resolved-secret-marker"));
            if let Err(error) = result {
                assert!(!error.to_string().contains("private-template-marker"));
                assert!(error.location().unwrap().excerpt.is_empty());
            }
        }
    }

    #[test]
    fn escaped_reference_keys_are_refused_in_flags_and_chat() {
        let f = Fixture::new();
        let meta = json_setting_metadata(r#""any""#);
        let (_, mut settings) = build(&f, &hook("usage", "tools", ""), &[("usage", &meta)]).unwrap();
        for text in [r#"{"\u0065nv":"KEY","format":"{}"}"#, r#"[{"e\u006ev":"KEY"}]"#] {
            assert!(matches!(
                settings.set_flag("fields", text),
                Err(SettingError::Reference { .. })
            ));
            assert!(matches!(
                settings.set_runtime("usage.fields", text),
                Err(SettingError::Reference { .. })
            ));
        }
    }

    #[test]
    fn nested_null_is_not_a_string() {
        let f = Fixture::new();
        for (ty, value) in [
            (r#"{"list":"string"}"#, "[null]"),
            (r#"{"map":"string"}"#, r#"{"x":null}"#),
        ] {
            let meta = json_setting_metadata(ty);
            let (_, mut settings) = build(&f, &hook("usage", "tools", ""), &[("usage", &meta)]).unwrap();
            assert!(matches!(
                settings.set_flag("fields", value),
                Err(SettingError::InvalidValue { .. })
            ));
            assert!(matches!(
                settings.set_runtime("usage.fields", value),
                Err(SettingError::InvalidValue { .. })
            ));
        }
    }

    #[test]
    fn flag_values_are_checked_against_the_nested_schema() {
        let f = Fixture::new();
        let list = json_setting_metadata(r#"{"list":{"enum":["tokens","cache","cost"]}}"#);
        let (_, mut settings) = build(&f, &hook("usage", "tools", ""), &[("usage", &list)]).unwrap();
        settings.set_flag("fields", r#"["tokens", "cost"]"#).unwrap();
        assert_eq!(
            settings.config_for("usage").unwrap().get("fields"),
            Some(r#"["tokens","cost"]"#)
        );
        let error = settings.set_flag("fields", r#"["tokens", "price"]"#).unwrap_err();
        assert_eq!(
            error.to_string(),
            r#"setting `usage.fields` cannot be `["tokens", "price"]`: it takes `fields[1]` as one of "tokens", "cache", "cost""#
        );
        let error = settings.set_flag("fields", r#""tokens""#).unwrap_err();
        assert_eq!(
            error.to_string(),
            r#"setting `usage.fields` cannot be `"tokens"`: it takes a list, each item one of "tokens", "cache", "cost""#
        );
        assert!(settings.set_flag("fields", "null").is_err());

        let table =
            json_setting_metadata(r#"{"map":{"table":[{"key":"input","doc":"D.","type":"float","required":true}]}}"#);
        let (_, mut settings) = build(&f, &hook("usage", "tools", ""), &[("usage", &table)]).unwrap();
        settings.set_runtime("usage.fields", r#"{"m": {"input": 1}}"#).unwrap();
        let error = settings
            .set_runtime("usage.fields", r#"{"m": {"inptu": 1}}"#)
            .unwrap_err();
        assert!(matches!(error, SettingError::InvalidValue { .. }), "{error:?}");
        assert!(
            error.to_string().contains("`fields.m` with only the keys input"),
            "{error}"
        );

        // Reference-shaped JSON is refused as a reference, format tables too.
        let any = json_setting_metadata(r#""json""#);
        let (_, mut settings) = build(&f, &hook("usage", "tools", ""), &[("usage", &any)]).unwrap();
        for reference in [
            r#"{"a": {"env": "HOME", "format": "Bearer {}"}}"#,
            r#"{ env = "HOME", format = "Bearer {}" }"#,
        ] {
            assert!(
                matches!(
                    settings.set_flag("fields", reference),
                    Err(SettingError::Reference { .. })
                ),
                "{reference}"
            );
        }
        settings.set_flag("fields", r#"{"a": [1, {"b": true}]}"#).unwrap();
        assert_eq!(settings.config_for("usage").unwrap().references().count(), 0);
    }

    #[test]
    fn settings_agree_with_the_config_keys_they_set() {
        let parse = |setting: &str, config: &str| {
            ComponentMetadata::parse([format!(
                r#"{{"settings":[{{"key":"k","doc":"D.",{setting}}}],"config":[{{"key":"k","doc":"D.",{config}}}]}}"#
            )
            .as_bytes()])
        };
        for (setting, config) in [
            (r#""type":"string""#, r#""type":"string""#),
            (r#""type":"int""#, r#""type":"float""#),
            (r#""type":"float""#, r#""type":"float""#),
            (r#""type":{"enum":["a","b"]}"#, r#""type":{"enum":["a","b"]}"#),
            (r#""type":{"enum":["a"]}"#, r#""type":"string""#),
            (r#""type":"json""#, r#""type":{"list":"int"}"#),
            (r#""type":"json""#, r#""type":{"map":"int"}"#),
            (r#""type":"json""#, r#""type":"json""#),
            (r#""type":"json","default":[1]"#, r#""type":{"list":"int"}"#),
        ] {
            parse(setting, config).unwrap_or_else(|error| panic!("{setting} {config}: {error}"));
        }
        for (setting, config, reason) in [
            (
                r#""type":"string""#,
                r#""type":"int""#,
                "config key `k` takes a whole number",
            ),
            (
                r#""type":{"enum":["a"]}"#,
                r#""type":{"enum":["a","b"]}"#,
                "takes one of",
            ),
            (r#""type":"json""#, r#""type":"string""#, "takes a string"),
            (r#""type":"string""#, r#""type":"secret""#, "takes a secret"),
            (r#""type":"json""#, r#""type":{"map":"secret"}"#, "takes a secret"),
            (
                r#""type":"json","default":["x"]"#,
                r#""type":{"list":"int"}"#,
                "its default is not `k[0]` as a whole number",
            ),
        ] {
            let error = parse(setting, config).unwrap_err();
            assert!(matches!(error, MetadataError::InvalidSetting { .. }), "{error:?}");
            assert!(error.to_string().contains(reason), "{setting} {config}: {error}");
        }
    }
}
