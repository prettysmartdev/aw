//! `aw ls`: the named manifests in the aw home.

use aw_data::{AwHome, ProcessEnv};
use serde::Serialize;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind};

/// What `aw ls` shows.
pub trait LsFrontend: Frontend {
    /// Shows the manifests (stdout).
    fn manifests(&mut self, list: &ManifestList);
}

/// `aw ls`, ready to run.
#[derive(Debug)]
pub struct LsCommand {
    env: ProcessEnv,
    json: bool,
}

/// The named manifests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestList {
    /// Where they live, as the user knows the path.
    pub dir: String,
    /// Each manifest, by name.
    pub manifests: Vec<ListedManifest>,
}

/// One named manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedManifest {
    /// Its name, as `aw run <name>` takes it.
    pub name: String,
    /// Its path, as the user knows it.
    pub path: String,
}

impl LsCommand {
    /// `aw ls` in `env`, printing JSON when `json` is set.
    pub fn new(env: ProcessEnv, json: bool) -> Self {
        Self { env, json }
    }

    /// Lists the manifests.
    pub fn run_with_frontend(self, frontend: &mut dyn LsFrontend) -> Result<ManifestList, AwError> {
        let home = AwHome::resolve(&self.env)?;
        let list = ManifestList {
            dir: display_path(&home.manifests_dir(), &self.env),
            manifests: home
                .manifest_names()
                .into_iter()
                .map(|name| ListedManifest {
                    path: display_path(&home.manifest_path(&name), &self.env),
                    name,
                })
                .collect(),
        };
        if self.json {
            frontend.print(&crate::json(&list));
        } else if list.manifests.is_empty() {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: format!("no manifests in {}; create one with `aw init`", list.dir),
                detail: None,
            });
        } else {
            frontend.manifests(&list);
        }
        Ok(list)
    }
}
