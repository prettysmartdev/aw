//! Choosing which manifest a command uses.

use std::path::{Path, PathBuf};

use crate::env::ProcessEnv;
use crate::home::AwHome;
use crate::manifest::validate_name;
use crate::vars;

/// Finds the manifest for a command.
///
/// First match wins: `-m, --manifest <path>`, then a name given to the
/// command (`aw run <name>`), then `$AW_MANIFEST` (a path if it contains `/`
/// or ends in `.toml`, else a name), then `./aw.toml`, then
/// `manifests/default.toml` in the aw home, which is `manifests/dev.toml`
/// in a dev build (see [`default_manifest_name`]).
#[derive(Debug, Clone, Default)]
pub struct ManifestLocator {
    path: Option<PathBuf>,
    name: Option<String>,
}

/// A manifest that was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedManifest {
    /// The manifest file.
    pub path: PathBuf,
    /// The name, for named manifests in the aw home.
    pub name: Option<String>,
    /// Whether the user did not choose it: it is the `aw.toml` of the
    /// directory aw started in, or a path from `$AW_MANIFEST`. Such a
    /// manifest runs only once the user approves it (`security.md` rule
    /// 26). One named with `-m`, or kept in the aw home, is the user's own
    /// choice.
    pub needs_approval: bool,
}

/// No manifest could be found.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LocateError {
    /// An explicit manifest path does not exist.
    #[error("manifest {} does not exist", path.display())]
    NotFound {
        /// The path given.
        path: PathBuf,
    },
    /// No named manifest has the given name.
    #[error("no manifest named `{name}` in {}", dir.display())]
    NamedNotFound {
        /// The name given.
        name: String,
        /// Where named manifests live.
        dir: PathBuf,
        /// The names that do exist.
        available: Vec<String>,
    },
    /// No manifest was given and none of the default places has one.
    #[error("no manifest found")]
    NoManifest {
        /// The places searched, in order.
        searched: Vec<PathBuf>,
    },
}

/// The named manifest bare `aw` and `aw init` create and use when nothing
/// else is chosen.
pub const DEFAULT_MANIFEST: &str = "default";

/// The named manifest a dev build uses instead of [`DEFAULT_MANIFEST`], so
/// it never changes the agent a release build runs.
pub const DEV_MANIFEST: &str = "dev";

/// The named manifest used when nothing else is chosen in `env`:
/// [`DEV_MANIFEST`] in a dev build, else [`DEFAULT_MANIFEST`].
pub fn default_manifest_name(env: &ProcessEnv) -> &'static str {
    if env.dev_build() {
        DEV_MANIFEST
    } else {
        DEFAULT_MANIFEST
    }
}

impl ManifestLocator {
    /// A locator with no explicit choice.
    pub fn new() -> Self {
        Self::default()
    }

    /// Uses the manifest at `path` (`-m, --manifest`).
    pub fn path(mut self, path: Option<PathBuf>) -> Self {
        self.path = path;
        self
    }

    /// Uses the named manifest `name` (`aw run <name>`).
    pub fn name(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }

    /// Finds the manifest.
    pub fn locate(&self, env: &ProcessEnv, home: &AwHome) -> Result<LocatedManifest, LocateError> {
        if let Some(path) = &self.path {
            return existing(env.absolute(path), None);
        }
        if let Some(name) = &self.name {
            return named(name, home);
        }
        if let Some(value) = env.var(vars::AW_MANIFEST) {
            return if value.contains('/') || value.ends_with(".toml") {
                existing(env.absolute(value), None).map(|mut located| {
                    located.needs_approval = true;
                    located
                })
            } else {
                named(value, home)
            };
        }
        let project = env.cwd().join("aw.toml");
        if project.is_file() {
            return Ok(LocatedManifest {
                path: project,
                name: None,
                needs_approval: true,
            });
        }
        let name = default_manifest_name(env);
        let default = home.manifest_path(name);
        if default.is_file() {
            return Ok(LocatedManifest {
                path: default,
                name: Some(name.to_string()),
                needs_approval: false,
            });
        }
        Err(LocateError::NoManifest {
            searched: vec![project, default],
        })
    }
}

fn existing(path: PathBuf, name: Option<String>) -> Result<LocatedManifest, LocateError> {
    if path.is_file() {
        Ok(LocatedManifest {
            path,
            name,
            needs_approval: false,
        })
    } else {
        Err(LocateError::NotFound { path })
    }
}

fn named(name: &str, home: &AwHome) -> Result<LocatedManifest, LocateError> {
    let dir = home.manifests_dir();
    let path = dir.join(format!("{name}.toml"));
    if validate_name(name).is_ok() && path.is_file() {
        return Ok(LocatedManifest {
            path,
            name: Some(name.to_string()),
            needs_approval: false,
        });
    }
    Err(LocateError::NamedNotFound {
        name: name.to_string(),
        available: manifest_names(&dir),
        dir,
    })
}

/// The names of the manifests in `dir`, sorted.
pub(crate) fn manifest_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let is_manifest = path.extension().is_some_and(|ext| ext == "toml");
            is_manifest.then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        env: ProcessEnv,
        home: AwHome,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cwd = dir.path().join("project");
            std::fs::create_dir_all(&cwd).unwrap();
            let env = ProcessEnv::new(&cwd).with_var("AW_HOME", dir.path().join("home").to_str().unwrap());
            let home = AwHome::resolve(&env).unwrap();
            std::fs::create_dir_all(home.manifests_dir()).unwrap();
            Self { _dir: dir, env, home }
        }

        fn touch(&self, path: &Path) -> PathBuf {
            std::fs::write(path, "").unwrap();
            path.to_path_buf()
        }

        fn locate(&self, locator: ManifestLocator) -> Result<LocatedManifest, LocateError> {
            locator.locate(&self.env, &self.home)
        }
    }

    #[test]
    fn resolution_order() {
        let mut f = Fixture::new();
        let default = f.touch(&f.home.manifests_dir().join("default.toml"));
        assert_eq!(f.locate(ManifestLocator::new()).unwrap().path, default);

        let project = f.touch(&f.env.cwd().join("aw.toml"));
        assert_eq!(f.locate(ManifestLocator::new()).unwrap().path, project);

        let work = f.touch(&f.home.manifests_dir().join("work.toml"));
        f.env = f.env.clone().with_var("AW_MANIFEST", "work");
        assert_eq!(f.locate(ManifestLocator::new()).unwrap().path, work);

        let review = f.touch(&f.home.manifests_dir().join("review.toml"));
        let by_name = f.locate(ManifestLocator::new().name(Some("review".into()))).unwrap();
        assert_eq!(by_name.path, review);
        assert_eq!(by_name.name.as_deref(), Some("review"));

        let explicit = f.touch(&f.env.cwd().join("other.toml"));
        let located = f
            .locate(
                ManifestLocator::new()
                    .name(Some("review".into()))
                    .path(Some("other.toml".into())),
            )
            .unwrap();
        assert_eq!(located.path, explicit);
    }

    #[test]
    fn a_dev_build_falls_back_to_dev_toml_not_default_toml() {
        let f = Fixture::new();
        f.touch(&f.home.manifests_dir().join("default.toml"));
        let dev_env = f.env.clone().with_dev_build(true);
        match ManifestLocator::new().locate(&dev_env, &f.home) {
            Err(LocateError::NoManifest { searched }) => {
                assert_eq!(searched[1], f.home.manifests_dir().join("dev.toml"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let dev = f.touch(&f.home.manifests_dir().join("dev.toml"));
        let located = ManifestLocator::new().locate(&dev_env, &f.home).unwrap();
        assert_eq!((located.path, located.name.as_deref()), (dev, Some("dev")));
        // Everything chosen explicitly, and ./aw.toml, still comes first.
        let project = f.touch(&f.env.cwd().join("aw.toml"));
        assert_eq!(ManifestLocator::new().locate(&dev_env, &f.home).unwrap().path, project);
        let named = ManifestLocator::new().name(Some("default".into()));
        assert_eq!(
            named.locate(&dev_env, &f.home).unwrap().name.as_deref(),
            Some("default")
        );
        // A release build never looks at dev.toml.
        std::fs::remove_file(&project).unwrap();
        assert_eq!(
            f.locate(ManifestLocator::new()).unwrap().name.as_deref(),
            Some("default")
        );
    }

    #[test]
    fn aw_manifest_may_be_a_path() {
        let f = Fixture::new();
        let file = f.touch(&f.env.cwd().join("custom.toml"));
        let env = f.env.clone().with_var("AW_MANIFEST", "custom.toml");
        assert_eq!(ManifestLocator::new().locate(&env, &f.home).unwrap().path, file);
    }

    #[test]
    fn missing_manifests_are_errors() {
        let f = Fixture::new();
        f.touch(&f.home.manifests_dir().join("work.toml"));
        f.touch(&f.home.manifests_dir().join("work.lock"));
        assert!(matches!(
            f.locate(ManifestLocator::new().path(Some("missing.toml".into()))),
            Err(LocateError::NotFound { .. })
        ));
        match f.locate(ManifestLocator::new().name(Some("nope".into()))) {
            Err(LocateError::NamedNotFound { available, .. }) => assert_eq!(available, vec!["work"]),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            f.locate(ManifestLocator::new().name(Some("../escape".into()))),
            Err(LocateError::NamedNotFound { .. })
        ));
        match f.locate(ManifestLocator::new()) {
            Err(LocateError::NoManifest { searched }) => assert_eq!(searched.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
    }
}
