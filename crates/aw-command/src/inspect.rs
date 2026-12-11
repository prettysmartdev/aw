//! `aw inspect`: what a component is and asks for.

use std::path::{Path, PathBuf};

use aw_data::{HookKind, PathOverrides, ProcessEnv};
use aw_engine::ComponentInfo;
use aw_engine::harness::Harness;
use serde::Serialize;

use crate::cache::role_paths;
use crate::component::ComponentArg;
use crate::error::{AwError, display_path};
use crate::frontend::Frontend;

/// What `aw inspect` shows.
pub trait InspectFrontend: Frontend {
    /// Shows the component (stdout).
    fn inspection(&mut self, report: &Inspection);
}

/// `aw inspect`, ready to run.
#[derive(Debug)]
pub struct InspectCommand {
    env: ProcessEnv,
    component: String,
    json: bool,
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

impl InspectCommand {
    /// `aw inspect <component>` in `env`, where `component` is a file or a
    /// registry source, printing JSON when `json` is set.
    pub fn new(env: ProcessEnv, component: &str, json: bool) -> Self {
        Self {
            env,
            component: component.to_string(),
            json,
        }
    }

    /// Reads or fetches the component and, for a tools hook, lists its
    /// tools.
    pub async fn run_with_frontend(self, frontend: &mut dyn InspectFrontend) -> Result<Inspection, AwError> {
        let component = ComponentArg::parse(&self.component, &self.env)?;
        let paths = || role_paths(&self.env, &PathOverrides::default());
        let loaded = component.load(&self.env, paths, frontend).await?;
        let info = loaded.info;
        let tools = if info.hooks.iter().any(|hook| hook.kind == HookKind::Tools) {
            let cache = paths().ok().map(|paths| paths.cache_dir().to_path_buf());
            tools(&loaded.file, cache).await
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
