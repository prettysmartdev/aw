//! `aw inspect`: what a component is and asks for.

use std::path::Path;

use aw_data::{ConfigType, HookKind, ProcessEnv, RolePaths};
use aw_engine::ComponentInfo;
use aw_engine::harness::Harness;
use aw_engine::hooks::HookError;
use serde::Serialize;

use crate::component::ComponentArg;
use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Notice};
use crate::structured::{ComponentSource, Permission, SetupPreset};
use crate::target::ManifestTarget;

/// What `aw inspect` shows.
pub trait InspectFrontend: Frontend {
    /// Shows the component (stdout).
    fn inspection(&mut self, report: &Inspection);
}

/// `aw inspect`, ready to run.
#[derive(Debug)]
pub struct InspectCommand {
    env: ProcessEnv,
    component: ComponentArg,
    paths: RolePaths,
    json: bool,
}

/// Builds an [`InspectCommand`].
#[derive(Debug)]
pub struct InspectCommandBuilder {
    env: ProcessEnv,
    component: String,
    target: ManifestTarget,
    json: bool,
}

impl InspectCommandBuilder {
    /// Prints JSON when `json` is set.
    pub fn json(mut self, json: bool) -> Self {
        self.json = json;
        self
    }

    /// Fetches into the cache of the manifest `target` selects, when it
    /// selects one.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Checks the component's source and finds the cache.
    pub fn build(self) -> Result<InspectCommand, AwError> {
        Ok(InspectCommand {
            component: ComponentArg::parse(&self.component, &self.env)?,
            paths: crate::cache::target_paths(&self.env, &self.target)?,
            env: self.env,
            json: self.json,
        })
    }
}

/// A component, as `aw inspect` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Inspection {
    /// The file as the user knows its path, or the registry source.
    pub path: String,
    /// Where it comes from: what [`path`](Self::path) shows.
    pub source: ComponentSource,
    /// The SHA-256 of its bytes.
    pub sha256: String,
    /// Its size in bytes.
    pub size: u64,
    /// The `aw:hooks` package its hook interfaces are from.
    pub world: String,
    /// The version of that package.
    pub hooks_version: String,
    /// The hooks it exports.
    pub hooks: Vec<InspectedHook>,
    /// Every interface it imports.
    pub imports: Vec<String>,
    /// The permissions it asks for, one capability each.
    pub requested: Vec<String>,
    /// The permissions it asks for, field by field, in the same order.
    pub requested_permissions: Vec<Permission>,
    /// Its setup presets, one each: what `aw add` and `aw init` would let
    /// it contact and which variable it would read, as
    /// `Anthropic: api.anthropic.com:443 with $ANTHROPIC_API_KEY`.
    pub setup: Vec<String>,
    /// Its setup presets, field by field, in the same order.
    pub setup_presets: Vec<SetupPreset>,
    /// The kinds in whose stacks it asks to stand above every other hook,
    /// in kind order.
    pub outermost: Vec<String>,
    /// The tools it offers, listed without config or grants: empty when it
    /// is no tools hook or offers none, none when it could not list them.
    pub tools: Option<Vec<InspectedTool>>,
    /// The settings it declares.
    pub settings: Vec<InspectedSetting>,
    /// The config keys it reads, without those aw sets itself; `None`
    /// when it does not declare them, so aw does not check its config.
    pub config: Option<Vec<InspectedConfigKey>>,
    /// Whether it exports slash commands, `aw:hooks/commands`.
    pub commands: bool,
}

/// One setting a component declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectedSetting {
    /// Its key in the hook's config.
    pub key: String,
    /// What it takes, as `a string` or `one of low, high`.
    pub takes: String,
    /// Its type, as the component declares it: `"string"` or
    /// `{"enum": ["low", "high"]}`.
    #[serde(rename = "type")]
    pub ty: serde_json::Value,
    /// Its default, as config holds it.
    pub default: Option<String>,
    /// The flag that sets it, without `--`.
    pub flag: Option<String>,
    /// The command that changes it while the session runs, without `/`.
    pub command: Option<String>,
    /// Whether it may change while the session runs.
    pub runtime: bool,
    /// What it is.
    pub doc: String,
}

impl InspectedSetting {
    /// One line: `key  takes  [default]  --flag  /command  doc`.
    pub fn line(&self) -> String {
        let mut parts = vec![self.key.clone(), self.takes.clone()];
        if let Some(default) = &self.default {
            parts.push(format!("[default: {default}]"));
        }
        if let Some(flag) = &self.flag {
            parts.push(format!("--{flag}"));
        }
        match &self.command {
            Some(command) => parts.push(format!("/{command}")),
            None if self.runtime => parts.push("/set".to_string()),
            None => {}
        }
        parts.push(self.doc.clone());
        parts.join("  ")
    }
}

/// One config key a component reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectedConfigKey {
    /// The key, as `config = { … }` names it.
    pub key: String,
    /// What it takes, as `a list of strings`.
    pub takes: String,
    /// Its type, as the component declares it: `{"list": "string"}`.
    #[serde(rename = "type")]
    pub ty: serde_json::Value,
    /// Its default as a manifest writes it, or in words when it is worked
    /// out at run time.
    pub default: Option<String>,
    /// Its default, when it is fixed.
    pub default_value: Option<serde_json::Value>,
    /// Its default in words, when it is worked out at run time.
    pub default_doc: Option<String>,
    /// Whether the hook cannot start without it.
    pub required: bool,
    /// Whether it takes a secret reference anywhere, written as
    /// `{ env = "NAME" }`.
    pub secret: bool,
    /// Where it takes secret references, by path: `*` for any name of a
    /// table, `[*]` for any item of a list, `.**` for anywhere inside, as
    /// `headers.*.*`. Empty when it takes none.
    pub secret_positions: Vec<String>,
    /// The key written with a value it takes, as a manifest's `config`
    /// writes it: `headers = { name = { name = { env = "NAME" } } }`; none
    /// for a key that takes one plain value, which `takes` says.
    pub example: Option<String>,
    /// What it does.
    pub doc: String,
}

impl InspectedConfigKey {
    /// The key of `decl`, as `aw inspect` and the model see it.
    pub(crate) fn of(decl: &aw_data::ConfigKeyDecl) -> Self {
        InspectedConfigKey {
            key: decl.key.clone(),
            takes: decl.ty.described(),
            ty: decl.ty.declared(),
            default: decl.default_text(),
            default_value: decl.default.clone(),
            default_doc: decl.default_doc.clone(),
            required: decl.required,
            secret: decl.ty.takes_secrets(),
            secret_positions: decl.ty.secret_positions(&aw_data::ConfigPath::key(&decl.key)),
            example: matches!(
                decl.ty,
                ConfigType::Secret
                    | ConfigType::List(_)
                    | ConfigType::Map(_)
                    | ConfigType::Table(_)
                    | ConfigType::Any { .. }
            )
            .then(|| format!("{} = {}", aw_data::ConfigPath::key(&decl.key), decl.example())),
            doc: decl.doc.clone(),
        }
    }

    /// One line: `key  takes  [default]  required  secrets at …  doc`.
    pub fn line(&self) -> String {
        let mut parts = vec![self.key.clone(), self.takes.clone()];
        if let Some(default) = &self.default {
            parts.push(format!("[default: {default}]"));
        }
        if self.required {
            parts.push("required".to_string());
        }
        match self.secret_positions.as_slice() {
            [] => {}
            [only] if *only == self.key => parts.push("secret".to_string()),
            positions => parts.push(format!("secrets at {}", positions.join(", "))),
        }
        parts.push(self.doc.clone());
        parts.join("  ")
    }

    /// The example, labelled: `e.g. headers = { … }`.
    pub fn example_line(&self) -> Option<String> {
        self.example.as_ref().map(|example| format!("e.g. {example}"))
    }
}

/// One hook a component exports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectedHook {
    /// Its kind.
    pub kind: String,
    /// Whether it calls the next hook of its stack.
    pub middleware: bool,
}

/// One tool a tools hook offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectedTool {
    /// Its name.
    pub name: String,
    /// The first sentence of its description.
    pub description: String,
    /// Its whole description, as the model reads it.
    pub full_description: String,
}

impl Inspection {
    /// The label of the list of tools.
    pub const TOOLS: &'static str = "tools";
    /// The label of the list of imports.
    pub const IMPORTS: &'static str = "imports";
    /// The label of the list of settings.
    pub const SETTINGS: &'static str = "settings";
    /// The label of the list of config keys.
    pub const CONFIG: &'static str = "config";

    /// The one-line fields a report shows, each with its label.
    pub fn fields(&self) -> Vec<(&'static str, String)> {
        let hooks: Vec<String> = self
            .hooks
            .iter()
            .map(|hook| {
                if hook.middleware {
                    format!("{} (middleware)", hook.kind)
                } else {
                    hook.kind.clone()
                }
            })
            .chain(self.commands.then(|| "commands".to_string()))
            .collect();
        let requested = if self.requested.is_empty() {
            "nothing".to_string()
        } else {
            self.requested.join(", ")
        };
        let mut fields = vec![
            ("sha256", self.sha256.clone()),
            ("size", format!("{} bytes", self.size)),
            ("world", self.world.clone()),
            ("hooks", hooks.join(", ")),
            ("requests", requested),
        ];
        if !self.setup.is_empty() {
            fields.push(("setup", self.setup.join("; ")));
        }
        if !self.outermost.is_empty() {
            fields.push(("outermost", self.outermost.join(", ")));
        }
        fields
    }
}

impl InspectCommand {
    /// Starts building `aw inspect <component>` in `env`, where
    /// `component` is a file or a registry source.
    pub fn builder(env: ProcessEnv, component: &str) -> InspectCommandBuilder {
        InspectCommandBuilder {
            env,
            component: component.to_string(),
            target: ManifestTarget::default(),
            json: false,
        }
    }

    /// Reads or fetches the component and, for a tools hook, lists its
    /// tools.
    pub async fn run_with_frontend(self, frontend: &mut dyn InspectFrontend) -> Result<Inspection, AwError> {
        let loaded = self
            .component
            .load(&self.env, || Ok(self.paths.clone()), frontend)
            .await?;
        let info = loaded.info;
        let tools = if info.hooks.iter().any(|hook| hook.kind == HookKind::Tools) {
            match tools(&loaded.file, self.paths.cache_dir()).await {
                Ok(tools) => Some(tools),
                Err(reason) => {
                    frontend.notice(Notice::Warning(format!(
                        "could not list {}'s tools: {reason}",
                        display_path(&info.path, &self.env)
                    )));
                    None
                }
            }
        } else {
            Some(Vec::new())
        };
        let report = Inspection {
            path: display_path(&info.path, &self.env),
            source: match &self.component {
                ComponentArg::File(path) => ComponentSource::File {
                    path: path.to_string_lossy().into_owned(),
                },
                ComponentArg::Registry { written, .. } => ComponentSource::Registry {
                    source: written.clone(),
                },
            },
            sha256: info.digest.to_string(),
            size: info.size,
            world: format!("aw:hooks@{}", ComponentInfo::hooks_version()),
            hooks_version: ComponentInfo::hooks_version().to_string(),
            hooks: info
                .hooks
                .iter()
                .map(|hook| InspectedHook {
                    kind: hook.kind.to_string(),
                    middleware: hook.middleware,
                })
                .collect(),
            imports: info.imports.clone(),
            requested: info.metadata.permissions.iter().map(ToString::to_string).collect(),
            requested_permissions: info.metadata.permissions.iter().map(Permission::from).collect(),
            setup: info
                .metadata
                .setup
                .iter()
                .map(|preset| {
                    format!(
                        "{}: {}",
                        aw_data::visible(&preset.label),
                        crate::models::reach(preset, &self.env)
                    )
                })
                .collect(),
            setup_presets: info
                .metadata
                .setup
                .iter()
                .map(|preset| SetupPreset::of(preset, &self.env))
                .collect(),
            outermost: info.metadata.outermost.iter().map(ToString::to_string).collect(),
            tools,
            settings: info
                .metadata
                .settings
                .iter()
                .map(|decl| InspectedSetting {
                    key: decl.key.clone(),
                    // A JSON setting takes what its config key takes,
                    // written as JSON.
                    takes: match (&decl.ty, config_type(&info.metadata, &decl.key)) {
                        (aw_data::SettingType::Json, Some(ty)) => format!("{}, as JSON", ty.described()),
                        _ => decl.ty.expected(),
                    },
                    ty: decl.ty.declared(),
                    default: decl.default.as_ref().map(aw_data::settings::encode),
                    flag: decl.flag.clone(),
                    command: decl.command.clone().filter(|_| decl.runtime),
                    runtime: decl.runtime,
                    doc: decl.doc.clone(),
                })
                .collect(),
            config: info.metadata.config.as_ref().map(|decls| {
                decls
                    .iter()
                    .filter(|decl| !decl.hidden)
                    .map(InspectedConfigKey::of)
                    .collect()
            }),
            commands: info.commands,
        };
        if self.json {
            frontend.print(&crate::json(&report));
        } else {
            frontend.inspection(&report);
        }
        Ok(report)
    }
}

/// The tools the component's tools hook lists, run without config or
/// grants and caching compiled code in `cache`; else why it cannot list
/// them that way.
async fn tools(component: &Path, cache: &Path) -> Result<Vec<InspectedTool>, String> {
    let harness = Harness::load(component).map_err(|error| error.to_string())?;
    let mut running = harness
        .cache_dir(cache)
        .kind(HookKind::Tools)
        .start()
        .await
        .map_err(|error| error.to_string())?;
    let listed = running.list().await;
    running.stop().await;
    let tools = match listed {
        Ok(Ok(tools)) => tools,
        Ok(Err(error)) => return Err(answered(&error)),
        Err(failure) => return Err(failure.to_string()),
    };
    Ok(tools
        .into_iter()
        .map(|tool| InspectedTool {
            description: first_sentence(&tool.description),
            full_description: tool.description,
            name: tool.name,
        })
        .collect())
}

/// What a hook that answered with `error` said. It is the component's own
/// text, so it is escaped.
fn answered(error: &HookError) -> String {
    match error {
        HookError::Unsupported => "it does not support listing them".to_string(),
        HookError::InvalidInput(message)
        | HookError::Backend(message)
        | HookError::Denied(message)
        | HookError::Failed(message)
        | HookError::Unavailable(message) => aw_data::visible(message),
    }
}

/// The type of the config key `key`, when the component declares it.
fn config_type<'a>(metadata: &'a aw_data::ComponentMetadata, key: &str) -> Option<&'a ConfigType> {
    metadata
        .config
        .as_ref()?
        .iter()
        .find(|decl| decl.key == key)
        .map(|decl| &decl.ty)
}

/// The first sentence of `text`, its lines joined.
fn first_sentence(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match joined.find(". ") {
        Some(end) => joined[..=end].to_string(),
        None => joined,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_are_cut_to_their_first_sentence() {
        assert_eq!(
            first_sentence("Reads a file. Long files\ncan be read in parts."),
            "Reads a file."
        );
        assert_eq!(first_sentence("Lists a\ndirectory"), "Lists a directory");
    }

    #[test]
    fn a_hooks_own_error_is_shown_escaped() {
        assert_eq!(
            answered(&HookError::Backend("no \u{1b}[2Kserver".into())),
            "no \\u{1b}[2Kserver"
        );
        assert_eq!(answered(&HookError::Unsupported), "it does not support listing them");
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    fn keys(config: &str) -> Vec<InspectedConfigKey> {
        let json = format!(r#"{{"aw":2,"config":[{config}]}}"#);
        aw_data::ComponentMetadata::parse([json.as_bytes()])
            .unwrap()
            .config
            .unwrap()
            .iter()
            .map(InspectedConfigKey::of)
            .collect()
    }

    #[test]
    fn structured_keys_show_their_type_secret_positions_and_an_example() {
        let keys = keys(concat!(
            r#"{"key":"headers","doc":"Headers by host.","type":{"map":{"map":"secret"}},"default":{}},"#,
            r#"{"key":"api_key","doc":"The key.","type":"secret","required":true},"#,
            r#"{"key":"timeout_ms","doc":"How long.","type":"int","default":30000},"#,
            r#"{"key":"prices","doc":"Prices.","type":{"map":{"table":["#,
            r#"{"key":"input","doc":"In.","type":"float","required":true},"#,
            r#"{"key":"output","doc":"Out.","type":"float","required":true}]}},"default":{}}"#,
        ));
        assert_eq!(
            keys[0].line(),
            "headers  a table of names to a table of names to a string or a secret { env = \"NAME\" }  [default: {}]  secrets at headers.*.*  Headers by host."
        );
        assert_eq!(
            keys[0].example_line().as_deref(),
            Some("e.g. headers = { name = { name = { env = \"NAME\" } } }")
        );
        assert_eq!(
            keys[1].line(),
            "api_key  a string or a secret { env = \"NAME\" }  required  secret  The key."
        );
        assert_eq!(
            keys[2].line(),
            "timeout_ms  a whole number  [default: 30000]  How long."
        );
        assert_eq!(keys[2].example_line(), None);
        assert!(keys[2].secret_positions.is_empty());
        assert_eq!(
            keys[3].example_line().as_deref(),
            Some("e.g. prices = { name = { input = 1.0, output = 1.0 } }")
        );
        assert_eq!(keys[3].takes, "a table of names to a table of `input` and `output`");
    }
}
