//! `aw cache`: free space in the cache of compiled code and fetched
//! components. What the cache holds is the engine's business: it prunes and
//! cleans its own store.

use aw_data::manifest::{LogSettings, ManifestPaths};
use aw_data::{AwHome, LocateError, Manifest, ManifestLocator, PathOverrides, ProcessEnv, RolePaths};
use aw_engine::{ComponentStore, Runtime};

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind, count};
use crate::prepare::size;
use crate::target::ManifestTarget;

/// Where aw keeps its files outside any manifest: the aw home's, moved by
/// `overrides` and the `AW_*` variables.
pub(crate) fn role_paths(env: &ProcessEnv, overrides: &PathOverrides) -> Result<RolePaths, AwError> {
    let home = AwHome::resolve(env)?;
    Ok(RolePaths::resolve(
        &home,
        overrides,
        env,
        &ManifestPaths::default(),
        &LogSettings::default(),
    ))
}

/// Where aw keeps its files for `target`: the `[aw.paths]` of the manifest
/// it selects, when there is one, else the aw home's; moved by its
/// overrides and the `AW_*` variables.
pub(crate) fn target_paths(env: &ProcessEnv, target: &ManifestTarget) -> Result<RolePaths, AwError> {
    let home = AwHome::resolve(env)?;
    let located = ManifestLocator::new()
        .path(target.path.clone())
        .name(target.name.clone())
        .locate(env, &home);
    match located {
        Ok(located) => {
            let manifest = Manifest::load(&located.path)?;
            Ok(RolePaths::resolve(
                &home,
                &target.overrides,
                env,
                &manifest.paths,
                &manifest.log,
            ))
        }
        Err(LocateError::NoManifest { .. }) => role_paths(env, &target.overrides),
        Err(error) => Err(error.into()),
    }
}

/// What `aw cache` removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheAction {
    /// Compiled code this build of aw cannot use, and unfinished downloads.
    Prune,
    /// All compiled code and every fetched component.
    Clean,
}

/// `aw cache`, ready to run.
#[derive(Debug)]
pub struct CacheCommand {
    env: ProcessEnv,
    action: CacheAction,
    paths: RolePaths,
}

/// Builds a [`CacheCommand`].
#[derive(Debug)]
pub struct CacheCommandBuilder {
    env: ProcessEnv,
    action: CacheAction,
    target: ManifestTarget,
}

/// What `aw cache` removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheOutcome {
    /// Files removed.
    pub files: usize,
    /// Their size in bytes.
    pub bytes: u64,
}

impl CacheCommand {
    /// Starts building `aw cache <action>` in `env`.
    pub fn builder(env: ProcessEnv, action: CacheAction) -> CacheCommandBuilder {
        CacheCommandBuilder {
            env,
            action,
            target: ManifestTarget::default(),
        }
    }

    /// Removes what the action names and reports how much.
    pub fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<CacheOutcome, AwError> {
        let runtime = Runtime::new()?;
        let store = ComponentStore::new(&runtime, &self.paths);
        let removed = match self.action {
            CacheAction::Prune => store.prune()?,
            CacheAction::Clean => store.clean()?,
        };
        let outcome = CacheOutcome {
            files: removed.files,
            bytes: removed.bytes,
        };
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(display_path(self.paths.cache_dir(), &self.env)),
            text: format!("removed {}", count(outcome.files, "file")),
            detail: Some(size(outcome.bytes)),
        });
        Ok(outcome)
    }
}

impl CacheCommandBuilder {
    /// Uses the cache of the manifest `target` selects, when it selects
    /// one, moved by its overrides.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Finds the cache.
    pub fn build(self) -> Result<CacheCommand, AwError> {
        Ok(CacheCommand {
            paths: target_paths(&self.env, &self.target)?,
            env: self.env,
            action: self.action,
        })
    }
}

impl std::str::FromStr for CacheAction {
    type Err = crate::usage::UsageError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "prune" => Ok(CacheAction::Prune),
            "clean" => Ok(CacheAction::Clean),
            other => Err(crate::usage::UsageError::InvalidChoice {
                what: "<ACTION>".to_string(),
                value: other.to_string(),
                choices: crate::catalogue::CACHE_ACTIONS,
            }),
        }
    }
}
