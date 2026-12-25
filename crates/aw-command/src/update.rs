//! `aw update`: pin a manifest's components to their current digests.

use aw_data::{Defaults, Lockfile, ProcessEnv, ResolvedManifest};
use aw_engine::{LockPolicy, Runtime};

use crate::error::{AwError, display_path};
use crate::frontend::{Status, StatusKind, count};
use crate::prepare::prepare;
use crate::target::{ManifestTarget, ResolveInputs};
use crate::trust::TrustFrontend;

/// What `aw update` shows, and how it asks whether to trust a manifest
/// the user did not choose, as `aw run` does.
pub trait UpdateFrontend: TrustFrontend {}

/// `aw update`, ready to run.
#[derive(Debug)]
pub struct UpdateCommand {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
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
    /// pin changed. Components must still pass every other check. A
    /// manifest the user did not choose is approved first, exactly as
    /// `aw run` asks (AW0152 with no terminal, AW0153 on a no), before
    /// anything of it is fetched, compiled or written.
    pub async fn run_with_frontend(mut self, frontend: &mut dyn UpdateFrontend) -> Result<UpdateOutcome, AwError> {
        crate::trust::ensure(&self.env, &self.target, &self.defaults, &self.manifest, true, frontend).await?;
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
        lock.save(&lock_path, self.manifest.links())?;
        // The pins the user just asked for are part of what is approved.
        self.manifest.pin(&lock);
        crate::trust::remember(&self.env, &self.manifest);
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

    /// Finds and resolves the manifest. A variable it reads need not be set.
    pub fn build(self) -> Result<UpdateCommand, AwError> {
        let manifest = self
            .target
            .resolve_from(&self.env, ResolveInputs::new(self.defaults.clone()).report_unset())?;
        Ok(UpdateCommand {
            env: self.env,
            target: self.target,
            defaults: self.defaults,
            manifest,
        })
    }
}
