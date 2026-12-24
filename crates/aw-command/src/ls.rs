//! `aw ls`: the named manifests in the aw home, and with `--sessions` the
//! sessions that can be resumed.

use aw_data::session::StoredSession;
use aw_data::{AwHome, ProcessEnv, rfc3339_millis};
use serde::Serialize;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind};
use crate::resume::display_dir;
use crate::target::ManifestTarget;

/// What `aw ls` shows.
pub trait LsFrontend: Frontend {
    /// Shows the manifests (stdout).
    fn manifests(&mut self, list: &ManifestList);
    /// Shows the sessions (stdout).
    fn sessions(&mut self, list: &SessionList);
}

/// `aw ls`, ready to run.
#[derive(Debug)]
pub struct LsCommand {
    env: ProcessEnv,
    target: ManifestTarget,
    sessions: bool,
    json: bool,
}

/// Builds an [`LsCommand`].
#[derive(Debug)]
pub struct LsCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    sessions: bool,
    json: bool,
}

impl LsCommandBuilder {
    /// Lists the sessions that can be resumed, instead of the manifests,
    /// when `sessions` is set.
    pub fn sessions(mut self, sessions: bool) -> Self {
        self.sessions = sessions;
        self
    }

    /// Looks for sessions where `target` keeps them too.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Prints JSON when `json` is set.
    pub fn json(mut self, json: bool) -> Self {
        self.json = json;
        self
    }

    /// Checks that there is an aw home to list.
    pub fn build(self) -> Result<LsCommand, AwError> {
        AwHome::resolve(&self.env)?;
        Ok(LsCommand {
            env: self.env,
            target: self.target,
            sessions: self.sessions,
            json: self.json,
        })
    }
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

/// The sessions `aw --resume` can carry on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionList {
    /// Each session, the most recently used first.
    pub sessions: Vec<ListedSession>,
}

/// One session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedSession {
    /// Its id, as `--resume` takes it.
    pub id: String,
    /// The manifest it runs, as the user knows the path.
    pub manifest: String,
    /// The directory it last ran in, as the user knows the path.
    pub directory: String,
    /// When it was last used, in UTC: `2026-12-24T10:31:00.000Z`.
    pub last_used: String,
    /// Whether another aw is using it now.
    pub in_use: bool,
}

impl SessionList {
    fn of(sessions: Vec<StoredSession>, env: &ProcessEnv) -> Self {
        Self {
            sessions: sessions
                .into_iter()
                .map(|session| ListedSession {
                    last_used: rfc3339_millis(session.last_used()),
                    in_use: session.in_use(),
                    manifest: display_path(&session.record.manifest.path, env),
                    directory: display_dir(&session.record.cwd, env),
                    id: session.id,
                })
                .collect(),
        }
    }
}

impl ListedSession {
    /// [`last_used`](Self::last_used) as a person reads it:
    /// `2026-12-24 10:31 UTC`.
    pub fn last_used_text(&self) -> String {
        let minute = self.last_used.get(..16).unwrap_or(&self.last_used);
        format!("{} UTC", minute.replace('T', " "))
    }
}

impl LsCommand {
    /// Starts building `aw ls` in `env`.
    pub fn builder(env: ProcessEnv) -> LsCommandBuilder {
        LsCommandBuilder {
            env,
            target: ManifestTarget::default(),
            sessions: false,
            json: false,
        }
    }

    /// Lists the manifests, or the sessions.
    pub fn run_with_frontend(self, frontend: &mut dyn LsFrontend) -> Result<(), AwError> {
        if self.sessions {
            self.list_sessions(frontend)
        } else {
            self.list_manifests(frontend)
        }
    }

    fn list_sessions(self, frontend: &mut dyn LsFrontend) -> Result<(), AwError> {
        let list = SessionList::of(crate::resume::sessions(&self.target, &self.env)?, &self.env);
        if self.json {
            frontend.print(&crate::json(&list));
        } else if list.sessions.is_empty() {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: "no sessions to resume; start one with `aw`".to_string(),
                detail: None,
            });
        } else {
            frontend.sessions(&list);
        }
        Ok(())
    }

    fn list_manifests(self, frontend: &mut dyn LsFrontend) -> Result<(), AwError> {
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
        Ok(())
    }
}
