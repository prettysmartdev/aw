//! Where a run writes: each role directory after flags, environment and
//! manifest overrides, and the layout inside them.

use std::path::{Path, PathBuf};

use crate::env::ProcessEnv;
use crate::home::AwHome;
use crate::manifest::{LogSettings, ManifestPaths};
use crate::vars;

/// Role overrides given as command-line flags, absolute.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathOverrides {
    /// `--state-dir`.
    pub state_dir: Option<PathBuf>,
    /// `--data-dir`.
    pub data_dir: Option<PathBuf>,
    /// `--cache-dir`.
    pub cache_dir: Option<PathBuf>,
    /// `--log-file`.
    pub log_file: Option<PathBuf>,
}

/// The directories one run uses.
///
/// Each role is chosen by the first of: a flag, an `AW_*` variable, the
/// manifest (`[aw.paths]`, `[aw] log.file`), the aw home. The cache is the
/// exception: a manifest never moves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolePaths {
    state: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    log_file: Option<PathBuf>,
}

impl RolePaths {
    /// Resolves each role.
    pub fn resolve(
        home: &AwHome,
        flags: &PathOverrides,
        env: &ProcessEnv,
        manifest: &ManifestPaths,
        log: &LogSettings,
    ) -> Self {
        let pick = |flag: &Option<PathBuf>, var: &str, from_manifest: &Option<PathBuf>, default: &Path| {
            flag.clone()
                .or_else(|| env.path_var(var))
                .or_else(|| from_manifest.clone())
                .unwrap_or_else(|| default.to_path_buf())
        };
        Self {
            state: pick(&flags.state_dir, vars::AW_STATE_DIR, &manifest.state, home.state_dir()),
            data: pick(&flags.data_dir, vars::AW_DATA_DIR, &manifest.data, home.data_dir()),
            // Never from the manifest: see `ManifestPaths`.
            cache: pick(&flags.cache_dir, vars::AW_CACHE_DIR, &None, home.cache_dir()),
            log_file: flags
                .log_file
                .clone()
                .or_else(|| env.path_var(vars::AW_LOG_FILE))
                .or_else(|| log.file.clone()),
        }
    }

    /// Session state and logs.
    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    /// Data components keep across sessions.
    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    /// The shared cache.
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    /// One session's directory: `state/sessions/<id>`.
    pub fn session_dir(&self, session_id: &str) -> PathBuf {
        self.state.join("sessions").join(session_id)
    }

    /// The JSONL log for one session: the configured log file, else
    /// `state/logs/<manifest>/<session>.jsonl`.
    pub fn log_file(&self, manifest_label: &str, session_id: &str) -> PathBuf {
        self.log_file.clone().unwrap_or_else(|| {
            self.state
                .join("logs")
                .join(manifest_label)
                .join(format!("{session_id}.jsonl"))
        })
    }

    /// Compiled components: `cache/compiled/<digest>-<engine>.cwasm`.
    pub fn compiled_dir(&self) -> PathBuf {
        self.cache.join("compiled")
    }

    /// Components fetched from registries, by digest:
    /// `cache/blobs/sha256/<digest>`, with `<digest>.partial` beside each
    /// download still in progress.
    pub fn blobs_dir(&self) -> PathBuf {
        self.cache.join("blobs").join("sha256")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> AwHome {
        AwHome::resolve(&ProcessEnv::new("/").with_var("AW_HOME", "/home")).unwrap()
    }

    #[test]
    fn defaults_come_from_the_home() {
        let paths = RolePaths::resolve(
            &home(),
            &PathOverrides::default(),
            &ProcessEnv::new("/work"),
            &ManifestPaths::default(),
            &LogSettings::default(),
        );
        assert_eq!(paths.state_dir(), Path::new("/home/state"));
        assert_eq!(paths.data_dir(), Path::new("/home/data"));
        assert_eq!(paths.cache_dir(), Path::new("/home/cache"));
        assert_eq!(paths.compiled_dir(), Path::new("/home/cache/compiled"));
        assert_eq!(paths.blobs_dir(), Path::new("/home/cache/blobs/sha256"));
        assert_eq!(paths.session_dir("s1"), Path::new("/home/state/sessions/s1"));
        assert_eq!(
            paths.log_file("default", "s1"),
            Path::new("/home/state/logs/default/s1.jsonl")
        );
    }

    #[test]
    fn flag_beats_env_beats_manifest_beats_home() {
        let manifest = ManifestPaths {
            state: Some("/m/state".into()),
            data: Some("/m/data".into()),
        };
        let log = LogSettings {
            file: Some("/m/log.jsonl".into()),
            ..LogSettings::default()
        };
        let env = ProcessEnv::new("/work")
            .with_var("AW_STATE_DIR", "env-state")
            .with_var("AW_DATA_DIR", "/e/data")
            .with_var("AW_LOG_FILE", "/e/log.jsonl");
        let flags = PathOverrides {
            state_dir: Some("/f/state".into()),
            ..PathOverrides::default()
        };
        let paths = RolePaths::resolve(&home(), &flags, &env, &manifest, &log);
        assert_eq!(paths.state_dir(), Path::new("/f/state"));
        assert_eq!(paths.data_dir(), Path::new("/e/data"));
        assert_eq!(paths.cache_dir(), Path::new("/home/cache"));
        assert_eq!(paths.log_file("x", "s"), Path::new("/e/log.jsonl"));

        let paths = RolePaths::resolve(&home(), &PathOverrides::default(), &env, &manifest, &log);
        assert_eq!(paths.state_dir(), Path::new("/work/env-state"));

        let paths = RolePaths::resolve(
            &home(),
            &PathOverrides::default(),
            &ProcessEnv::new("/work"),
            &manifest,
            &log,
        );
        assert_eq!(paths.state_dir(), Path::new("/m/state"));
        assert_eq!(paths.log_file("x", "s"), Path::new("/m/log.jsonl"));
    }
}
