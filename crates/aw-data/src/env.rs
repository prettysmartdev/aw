//! A snapshot of the process environment, so resolution is explicit and
//! testable instead of reading globals.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Environment variables, the user's home directory and the working directory
/// aw was started in, and whether this build of aw is a dev build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessEnv {
    vars: BTreeMap<String, String>,
    home_dir: Option<PathBuf>,
    cwd: PathBuf,
    dev_build: bool,
}

impl ProcessEnv {
    /// Captures the current process environment.
    pub fn capture() -> io::Result<Self> {
        Ok(Self {
            vars: std::env::vars_os()
                .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
                .collect(),
            home_dir: std::env::home_dir(),
            cwd: std::env::current_dir()?,
            dev_build: cfg!(feature = "dev"),
        })
    }

    /// An environment with no variables, no home directory and `cwd` as the
    /// working directory. Add to it with [`ProcessEnv::with_var`] and
    /// [`ProcessEnv::with_home_dir`].
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            vars: BTreeMap::new(),
            home_dir: None,
            cwd: cwd.into(),
            dev_build: false,
        }
    }

    /// Returns this environment as a dev build of aw sees it when `dev` is
    /// true, else as a release build does.
    pub fn with_dev_build(mut self, dev: bool) -> Self {
        self.dev_build = dev;
        self
    }

    /// Whether this is a dev build of aw, built with the `dev` feature
    /// (`make dev`): it uses `manifests/dev.toml` and the components in
    /// [`dev_components_dir`](crate::dev_components_dir) by default, and
    /// says which manifest it uses.
    pub fn dev_build(&self) -> bool {
        self.dev_build
    }

    /// Returns this environment with `name` set to `value`.
    pub fn with_var(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.vars.insert(name.into(), value.into());
        self
    }

    /// Returns this environment with `dir` as the user's home directory.
    pub fn with_home_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(dir.into());
        self
    }

    /// The value of `name`, if it is set and not empty.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    /// The user's home directory.
    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    /// The directory aw was started in.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// `path` made absolute against the working directory.
    pub fn absolute(&self, path: impl AsRef<Path>) -> PathBuf {
        self.cwd.join(path)
    }

    /// The value of `name` as an absolute path, if set.
    pub fn path_var(&self, name: &str) -> Option<PathBuf> {
        self.var(name).map(|value| self.absolute(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_values_count_as_unset() {
        let env = ProcessEnv::new("/work").with_var("A", "").with_var("B", "x");
        assert_eq!(env.var("A"), None);
        assert_eq!(env.var("B"), Some("x"));
    }

    #[test]
    fn path_vars_resolve_against_cwd() {
        let env = ProcessEnv::new("/work").with_var("REL", "state").with_var("ABS", "/s");
        assert_eq!(env.path_var("REL"), Some(PathBuf::from("/work/state")));
        assert_eq!(env.path_var("ABS"), Some(PathBuf::from("/s")));
    }
}
