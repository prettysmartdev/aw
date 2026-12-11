//! `aw run`: run an agent.

use aw_data::{Defaults, Lockfile, ProcessEnv, ResolvedManifest};
use aw_engine::{EngineError, LockPolicy, Runtime, Session, SessionEvent, SessionFrontend};

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Notice, Status, StatusKind, count};
use crate::prepare::prepare;
use crate::target::ManifestTarget;

/// What `aw run` shows while an agent runs.
pub trait RunFrontend: Frontend {}

/// `aw run`, ready to run.
#[derive(Debug)]
pub struct RunCommand {
    env: ProcessEnv,
    manifest: ResolvedManifest,
}

/// Builds a [`RunCommand`].
#[derive(Debug)]
pub struct RunCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
}

/// How a run that completed ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    /// The session's id.
    pub session_id: String,
}

impl RunCommand {
    /// Starts building `aw run` in `env`.
    pub fn builder(env: ProcessEnv) -> RunCommandBuilder {
        RunCommandBuilder {
            env,
            target: ManifestTarget::default(),
            defaults: Defaults::builtin(),
        }
    }

    /// The manifest it runs.
    pub fn manifest(&self) -> &ResolvedManifest {
        &self.manifest
    }

    /// Loads the components, pins new ones in the lock file and runs the
    /// driver to completion.
    pub async fn run_with_frontend(self, frontend: &mut dyn RunFrontend) -> Result<RunOutcome, AwError> {
        let runtime = Runtime::new()?;
        let lock_path = self.manifest.lock_path();
        let mut lock = Lockfile::load(&lock_path)?;
        let pinned = lock.pins().len();
        let prepared = prepare(&runtime, &self.manifest, &mut lock, LockPolicy::Verify, frontend)?;
        if prepared.lock_changed() {
            lock.save(&lock_path)?;
            if pinned == 0 {
                frontend.status(Status {
                    kind: StatusKind::Done,
                    subject: Some(display_path(&lock_path, &self.env)),
                    text: format!("pinned {}", count(lock.pins().len(), "component")),
                    detail: None,
                });
            }
        }
        let session = Session::builder(&runtime, &self.manifest, &prepared, &self.env).build()?;
        let outcome = session.run_with_frontend(&mut Events(frontend)).await?;
        frontend.status(Status {
            kind: StatusKind::Info,
            subject: None,
            text: "session".to_string(),
            detail: Some(outcome.id.clone()),
        });
        Ok(RunOutcome { session_id: outcome.id })
    }
}

impl RunCommandBuilder {
    /// Runs the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Uses `defaults` instead of the release's default hooks.
    pub fn defaults(mut self, defaults: Defaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// Finds and resolves the manifest.
    pub fn build(self) -> Result<RunCommand, AwError> {
        let manifest = self.target.resolve_with(&self.env, self.defaults)?;
        Ok(RunCommand {
            env: self.env,
            manifest,
        })
    }
}

/// Turns session events into notices.
struct Events<'a>(&'a mut dyn RunFrontend);

impl SessionFrontend for Events<'_> {
    fn event(&mut self, event: SessionEvent) {
        let notice = match event {
            SessionEvent::Log(record) => Notice::Log {
                level: record.level,
                source: record.hook,
                message: record.message,
            },
            SessionEvent::Denied(denial) => Notice::Error(AwError::Denied(denial)),
            SessionEvent::HookFailed(failure) => Notice::Error(AwError::Engine(EngineError::HookFailed(failure))),
        };
        self.0.notice(notice);
    }
}
