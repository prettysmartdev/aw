//! `aw cache`: free space in the compile cache.

use std::path::{Path, PathBuf};

use aw_data::manifest::{LogSettings, ManifestPaths};
use aw_data::{AwHome, PathOverrides, ProcessEnv, RolePaths};
use aw_engine::Runtime;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind, count};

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
    /// Compiled code this build of aw cannot use.
    Prune,
    /// All compiled code.
    Clean,
}

/// `aw cache`, ready to run.
#[derive(Debug)]
pub struct CacheCommand {
    env: ProcessEnv,
    action: CacheAction,
    compiled_dir: PathBuf,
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
            compiled_dir: paths.compiled_dir(),
        })
    }

    /// Removes the compiled code and reports how much.
    pub fn run_with_frontend(self, frontend: &mut dyn Frontend) -> Result<CacheOutcome, AwError> {
        let keep = match self.action {
            CacheAction::Prune => Some(format!("-{}.cwasm", Runtime::new()?.engine_hash())),
            CacheAction::Clean => None,
        };
        let mut outcome = CacheOutcome { files: 0, bytes: 0 };
        for path in compiled(&self.compiled_dir)? {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if keep.as_ref().is_some_and(|keep| name.ends_with(keep.as_str())) {
                continue;
            }
            let bytes = std::fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0);
            std::fs::remove_file(&path).map_err(AwError::io("remove", &path))?;
            outcome.files += 1;
            outcome.bytes += bytes;
        }
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(display_path(&self.compiled_dir, &self.env)),
            text: format!("removed {}", count(outcome.files, "file")),
            detail: Some(megabytes(outcome.bytes)),
        });
        Ok(outcome)
    }
}

/// The compiled components in `dir`; none when it does not exist.
fn compiled(dir: &Path) -> Result<Vec<PathBuf>, AwError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(AwError::io("read", dir)(source)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(AwError::io("read", dir))?.path();
        if path.extension().is_some_and(|ext| ext == "cwasm") {
            files.push(path);
        }
    }
    Ok(files)
}

/// A size as a user reads it: `4.1 MB`.
pub(crate) fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(megabytes(4_130_000), "4.1 MB");
        assert_eq!(megabytes(0), "0.0 MB");
    }
}
