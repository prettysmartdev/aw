//! The aw home: where named manifests, the cache, plugin data and session
//! state live.

use std::path::{Path, PathBuf};

use crate::env::ProcessEnv;

/// The four directories of the aw home.
///
/// Chosen in this order: `$AW_HOME`; else `~/.aw` if it exists; else the XDG
/// base directories (`$XDG_CONFIG_HOME/aw`, `$XDG_CACHE_HOME/aw`,
/// `$XDG_DATA_HOME/aw`, `$XDG_STATE_HOME/aw`, with the usual defaults under
/// the home directory). `$AW_CONFIG_DIR` moves the config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwHome {
    config: PathBuf,
    cache: PathBuf,
    data: PathBuf,
    state: PathBuf,
}

/// The aw home could not be determined.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HomeError {
    /// Neither `AW_HOME` nor a home directory is available.
    #[error("cannot find a home directory for aw: AW_HOME is not set and the user has no home directory")]
    NoHome,
}

impl AwHome {
    /// Resolves the aw home from the environment.
    pub fn resolve(env: &ProcessEnv) -> Result<Self, HomeError> {
        let mut home = if let Some(root) = env.path_var("AW_HOME") {
            Self::single(&root)
        } else {
            let user_home = env.home_dir().ok_or(HomeError::NoHome)?;
            let dot_aw = user_home.join(".aw");
            if dot_aw.is_dir() {
                Self::single(&dot_aw)
            } else {
                Self::xdg(env, user_home)
            }
        };
        if let Some(config) = env.path_var("AW_CONFIG_DIR") {
            home.config = config;
        }
        Ok(home)
    }

    /// A home whose four roles are subdirectories of `root`.
    fn single(root: &Path) -> Self {
        Self {
            config: root.join("config"),
            cache: root.join("cache"),
            data: root.join("data"),
            state: root.join("state"),
        }
    }

    fn xdg(env: &ProcessEnv, user_home: &Path) -> Self {
        let base = |var: &str, default: &str| {
            env.var(var)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| user_home.join(default))
                .join("aw")
        };
        Self {
            config: base("XDG_CONFIG_HOME", ".config"),
            cache: base("XDG_CACHE_HOME", ".cache"),
            data: base("XDG_DATA_HOME", ".local/share"),
            state: base("XDG_STATE_HOME", ".local/state"),
        }
    }

    /// Named manifests, their locks and aw's own settings.
    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    /// The shared, content-addressed cache. Safe to delete.
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    /// Data components keep across sessions.
    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    /// Session state and logs.
    pub fn state_dir(&self) -> &Path {
        &self.state
    }

    /// Where named manifests live: `manifests/<name>.toml`.
    pub fn manifests_dir(&self) -> PathBuf {
        self.config.join("manifests")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aw_home_wins_and_holds_every_role() {
        let env = ProcessEnv::new("/work").with_var("AW_HOME", "home").with_home_dir("/u");
        let home = AwHome::resolve(&env).unwrap();
        assert_eq!(home.config_dir(), Path::new("/work/home/config"));
        assert_eq!(home.cache_dir(), Path::new("/work/home/cache"));
        assert_eq!(home.data_dir(), Path::new("/work/home/data"));
        assert_eq!(home.state_dir(), Path::new("/work/home/state"));
        assert_eq!(home.manifests_dir(), Path::new("/work/home/config/manifests"));
    }

    #[test]
    fn dot_aw_is_used_when_present() {
        let user = tempfile::tempdir().unwrap();
        std::fs::create_dir(user.path().join(".aw")).unwrap();
        let env = ProcessEnv::new("/work")
            .with_home_dir(user.path())
            .with_var("XDG_STATE_HOME", "/xdg/state");
        let home = AwHome::resolve(&env).unwrap();
        assert_eq!(home.state_dir(), user.path().join(".aw/state"));
    }

    #[test]
    fn xdg_directories_are_used_otherwise() {
        let user = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new("/work")
            .with_home_dir(user.path())
            .with_var("XDG_STATE_HOME", "/xdg/state")
            .with_var("XDG_CACHE_HOME", "relative/ignored");
        let home = AwHome::resolve(&env).unwrap();
        assert_eq!(home.state_dir(), Path::new("/xdg/state/aw"));
        assert_eq!(home.cache_dir(), user.path().join(".cache/aw"));
        assert_eq!(home.config_dir(), user.path().join(".config/aw"));
        assert_eq!(home.data_dir(), user.path().join(".local/share/aw"));
    }

    #[test]
    fn config_dir_can_be_moved() {
        let env = ProcessEnv::new("/work")
            .with_var("AW_HOME", "/h")
            .with_var("AW_CONFIG_DIR", "/c");
        let home = AwHome::resolve(&env).unwrap();
        assert_eq!(home.config_dir(), Path::new("/c"));
        assert_eq!(home.state_dir(), Path::new("/h/state"));
    }

    #[test]
    fn no_home_is_an_error() {
        assert_eq!(AwHome::resolve(&ProcessEnv::new("/work")), Err(HomeError::NoHome));
    }
}
