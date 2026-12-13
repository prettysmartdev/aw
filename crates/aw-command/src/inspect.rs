//! `aw inspect`: what a component is and asks for.

use std::path::{Path, PathBuf};

use aw_data::{HookKind, ProcessEnv, RolePaths};
use aw_engine::ComponentInfo;
use aw_engine::harness::Harness;
use serde::Serialize;

use crate::component::ComponentArg;
use crate::error::{AwError, display_path};
use crate::frontend::Frontend;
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
    /// The SHA-256 of its bytes.
    pub sha256: String,
    /// Its size in bytes.
    pub size: u64,
    /// The `aw:hooks` package its hook interfaces are from.
    pub world: String,
    /// The hooks it exports.
    pub hooks: Vec<InspectedHook>,
    /// Every interface it imports.
    pub imports: Vec<String>,
    /// The permissions it asks for, one capability each.
    pub requested: Vec<String>,
    /// The tools it offers, when it is a tools hook that lists them without
    /// config.
    pub tools: Vec<InspectedTool>,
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
    /// Its default as a manifest writes it, or in words when it is worked
    /// out at run time.
    pub default: Option<String>,
    /// Whether the hook cannot start without it.
    pub required: bool,
    /// Whether it holds a secret, written as `{ env = "NAME" }`.
    pub secret: bool,
    /// What it does.
    pub doc: String,
}

impl InspectedConfigKey {
    /// One line: `key  takes  [default]  required  secret  doc`.
    pub fn line(&self) -> String {
        let mut parts = vec![self.key.clone(), self.takes.clone()];
        if let Some(default) = &self.default {
            parts.push(format!("[default: {default}]"));
        }
        if self.required {
            parts.push("required".to_string());
        }
        if self.secret {
            parts.push("secret".to_string());
        }
        parts.push(self.doc.clone());
        parts.join("  ")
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
        vec![
            ("sha256", self.sha256.clone()),
            ("size", format!("{} bytes", self.size)),
            ("world", self.world.clone()),
            ("hooks", hooks.join(", ")),
            ("requests", requested),
        ]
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
            tools(&loaded.file, Some(self.paths.cache_dir().to_path_buf())).await
        } else {
            Vec::new()
        };
        let report = Inspection {
            path: display_path(&info.path, &self.env),
            sha256: info.digest.to_string(),
            size: info.size,
            world: format!("aw:hooks@{}", ComponentInfo::hooks_version()),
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
            tools,
            settings: info
                .metadata
                .settings
                .iter()
                .map(|decl| InspectedSetting {
                    key: decl.key.clone(),
                    takes: decl.ty.expected(),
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
                    .map(|decl| InspectedConfigKey {
                        key: decl.key.clone(),
                        takes: decl.ty.described(),
                        default: decl.default_text(),
                        required: decl.required,
                        secret: decl.secret,
                        doc: decl.doc.clone(),
                    })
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
/// grants and caching compiled code in `cache`; none when it cannot list
/// them that way.
async fn tools(component: &Path, cache: Option<PathBuf>) -> Vec<InspectedTool> {
    let Ok(mut harness) = Harness::load(component) else {
        return Vec::new();
    };
    if let Some(cache) = cache {
        harness = harness.cache_dir(cache);
    }
    let Ok(mut running) = harness.kind(HookKind::Tools).start().await else {
        return Vec::new();
    };
    let listed = running.list().await;
    running.stop().await;
    match listed {
        Ok(Ok(tools)) => tools
            .into_iter()
            .map(|tool| InspectedTool {
                description: first_sentence(&tool.description),
                name: tool.name,
            })
            .collect(),
        _ => Vec::new(),
    }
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
}
