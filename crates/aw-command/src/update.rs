//! `aw update`: pin a manifest's components to their current digests.

use aw_data::{Defaults, Lockfile, ProcessEnv, ResolvedManifest};
use aw_engine::{LockPolicy, Runtime};

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind, count};
use crate::prepare::prepare;
use crate::target::ManifestTarget;

/// What `aw update` shows.
pub trait UpdateFrontend: Frontend {}

/// `aw update`, ready to run.
#[derive(Debug)]
pub struct UpdateCommand {
    env: ProcessEnv,
    manifest: ResolvedManifest,
}

/// Builds an [`UpdateCommand`].
#[derive(Debug)]
pub struct UpdateCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
}

/// What `aw update` changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOutcome {
    /// How many hooks were pinned to a new digest or source, or unpinned.
    pub changed: usize,
}

impl UpdateCommand {
    /// The environment it runs in and the manifest it uses.
    pub(crate) fn manifest_in(&self) -> (&ProcessEnv, &std::path::Path) {
        (&self.env, self.manifest.manifest_path())
    }

    /// Starts building `aw update` in `env`.
    pub fn builder(env: ProcessEnv) -> UpdateCommandBuilder {
        UpdateCommandBuilder {
            defaults: Defaults::builtin(&env),
            env,
            target: ManifestTarget::default(),
        }
    }

    /// Loads and checks every component and rewrites the lock file when a
    /// pin changed. Components must still pass every other check.
    pub async fn run_with_frontend(mut self, frontend: &mut dyn UpdateFrontend) -> Result<UpdateOutcome, AwError> {
        let runtime = Runtime::new()?;
        let lock_path = self.manifest.lock_path();
        let mut lock = Lockfile::load(&lock_path)?;
        let before = lock.clone();
        let prepared = prepare(
            &runtime,
            &mut self.manifest,
            &self.env,
            &mut lock,
            LockPolicy::Repin,
            frontend,
        )
        .await?;
        if !prepared.lock_changed() {
            return Ok(UpdateOutcome { changed: 0 });
        }
        lock.save(&lock_path)?;
        let changed = before
            .pins()
            .keys()
            .chain(lock.pins().keys())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .filter(|hook| before.pins().get(*hook) != lock.pins().get(*hook))
            .count();
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(display_path(&lock_path, &self.env)),
            text: format!("updated {}", count(changed, "pin")),
            detail: None,
        });
        Ok(UpdateOutcome { changed })
    }
}

impl UpdateCommandBuilder {
    /// Updates the lock of the manifest `target` selects.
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
    pub fn build(self) -> Result<UpdateCommand, AwError> {
        let manifest = self.target.resolve_with(&self.env, self.defaults)?;
        Ok(UpdateCommand {
            env: self.env,
            manifest,
        })
    }
}
