//! `aw cache`: free space in the cache of compiled code and fetched
//! components.

use std::path::{Path, PathBuf};

use aw_data::manifest::{LogSettings, ManifestPaths};
use aw_data::{AwHome, PathOverrides, ProcessEnv, RolePaths};
use aw_engine::Runtime;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind, count};
use crate::prepare::size;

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
    cache_dir: PathBuf,
    compiled_dir: PathBuf,
    blobs_dir: PathBuf,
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
    /// `aw cache <action>` in `env`, with the cache moved by `overrides`.
    pub fn new(env: ProcessEnv, action: CacheAction, overrides: &PathOverrides) -> Result<Self, AwError> {
        let paths = role_paths(&env, overrides)?;
        Ok(Self {
            env,
            action,
            cache_dir: paths.cache_dir().to_path_buf(),
            compiled_dir: paths.compiled_dir(),
            blobs_dir: paths.blobs_dir(),
        })
    }

    /// Removes what the action names and reports how much.
    pub fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<CacheOutcome, AwError> {
        let usable = format!("-{}.cwasm", Runtime::new()?.engine_hash());
        let removed = |path: &Path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match self.action {
                CacheAction::Prune => {
                    (name.ends_with(".cwasm") && !name.ends_with(usable.as_str())) || name.ends_with(".partial")
                }
                CacheAction::Clean => true,
            }
        };
        let mut outcome = CacheOutcome { files: 0, bytes: 0 };
        for path in files(&self.compiled_dir)?.into_iter().chain(files(&self.blobs_dir)?) {
            if !removed(&path) {
                continue;
            }
            let bytes = std::fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0);
            std::fs::remove_file(&path).map_err(AwError::io("remove", &path))?;
            outcome.files += 1;
            outcome.bytes += bytes;
        }
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(display_path(&self.cache_dir, &self.env)),
            text: format!("removed {}", count(outcome.files, "file")),
            detail: Some(size(outcome.bytes)),
        });
        Ok(outcome)
    }
}

/// The files in `dir`; none when it does not exist.
fn files(dir: &Path) -> Result<Vec<PathBuf>, AwError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(AwError::io("read", dir)(source)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(AwError::io("read", dir))?;
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            files.push(entry.path());
        }
    }
    Ok(files)
}
