//! [`ModelCatalog`]: the models one model hook offers, asked of the hook
//! itself through `model.models`, before it is written into a manifest.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use aw_data::manifest::{NEW_MANIFEST_HEADER, NewHook};
use aw_data::{
    AwHome, Defaults, Digest, HomeError, HookKind, Lockfile, Manifest, ManifestError, PathOverrides, ProcessEnv,
    RegistryAuth, ResolvedManifest, SourceFile,
};

use crate::hooks::HookError;
use crate::{ComponentStore, EngineError, FetchObserver, HookFailure, LockPolicy, Runtime, Session};

/// One model hook to ask: the entry `aw init` or `aw add` would write, and
/// the digest its component must have.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
    /// The manifest entry, with the config and grants it would be written
    /// with. Its `kind` is ignored: the hook is asked as a model hook.
    pub hook: NewHook,
    /// The digest the component must match, as a published default's pin.
    pub sha256: Option<Digest>,
}

/// A model a model hook offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedModel {
    /// The id its `model` config takes.
    pub id: String,
    /// A name for people, when the provider gives one.
    pub label: Option<String>,
}

/// Why a model hook could not list its models. Callers fall back to the
/// models its component's setup preset names.
#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    /// The entry, written into a manifest, is invalid.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// The aw home could not be used.
    #[error(transparent)]
    Home(#[from] HomeError),
    /// Loading or starting the hook failed.
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// The hook trapped or ran out of time or memory.
    #[error(transparent)]
    Failed(#[from] HookFailure),
    /// The hook does not list models.
    #[error("it does not list its models")]
    Unsupported,
    /// The hook answered with an error, such as an unreachable provider.
    #[error("{0}")]
    Answered(String),
    /// The scratch directory could not be created.
    #[error("could not create {}", path.display())]
    Scratch {
        /// The directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// The future [`ModelCatalog::models`] returns.
pub type CatalogFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<ListedModel>, CatalogError>> + 'a>>;

/// Lists the models one model hook offers. Layer 2 asks through this trait
/// so tests can answer without a component.
pub trait ModelCatalog {
    /// Starts `entry` alone, sandboxed with exactly the grants it would be
    /// written with, in `env`, and asks its `models`.
    fn models<'a>(
        &'a self,
        entry: &'a CatalogEntry,
        env: &'a ProcessEnv,
        observer: &'a mut dyn FetchObserver,
    ) -> CatalogFuture<'a>;
}

/// The [`ModelCatalog`] that runs the hook in this engine.
#[derive(Debug, Clone)]
pub struct EngineCatalog {
    cache_dir: PathBuf,
    auth: RegistryAuth,
}

/// The name the hook has in its one-entry manifest.
const ENTRY: &str = "catalog";

impl EngineCatalog {
    /// Caches fetched and compiled components in `cache_dir`, as a session
    /// does.
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            auth: RegistryAuth::default(),
        }
    }

    /// Sends `auth`'s credentials to their registries.
    pub fn registry_auth(mut self, auth: RegistryAuth) -> Self {
        self.auth = auth;
        self
    }

    async fn list(
        &self,
        entry: &CatalogEntry,
        env: &ProcessEnv,
        observer: &mut dyn FetchObserver,
    ) -> Result<Vec<ListedModel>, CatalogError> {
        let scratch = tempfile::tempdir().map_err(|source| CatalogError::Scratch {
            path: std::env::temp_dir(),
            source,
        })?;
        let manifest = Manifest::parse(SourceFile::new(scratch.path().join("aw.toml"), manifest_text(entry)))?;
        let home = AwHome::resolve(env)?;
        let mut resolved = ResolvedManifest::builder(manifest, env, &home)
            .defaults(Defaults::default())
            .overrides(overrides(&self.cache_dir, scratch.path()))
            .without_driver()
            .build()?;
        let runtime = Runtime::new()?;
        let store = ComponentStore::new(&runtime, resolved.paths()).registry_auth(self.auth.clone());
        let prepared = store
            .prepare(&mut resolved, &mut Lockfile::default(), LockPolicy::Verify, observer)
            .await?;
        let live = Session::builder(&runtime, &resolved, &prepared, env).build()?.start();
        let answer = match live.hook(ENTRY) {
            Some(hook) => hook.models().await,
            None => Ok(Err(HookError::Unsupported)),
        };
        live.stop().await;
        match answer? {
            Ok(models) => Ok(models
                .into_iter()
                .map(|model| ListedModel {
                    id: model.id,
                    label: model.label,
                })
                .collect()),
            Err(HookError::Unsupported) => Err(CatalogError::Unsupported),
            Err(
                HookError::InvalidInput(message)
                | HookError::Backend(message)
                | HookError::Denied(message)
                | HookError::Failed(message)
                | HookError::Unavailable(message),
            ) => Err(CatalogError::Answered(message)),
        }
    }
}

impl ModelCatalog for EngineCatalog {
    fn models<'a>(
        &'a self,
        entry: &'a CatalogEntry,
        env: &'a ProcessEnv,
        observer: &'a mut dyn FetchObserver,
    ) -> CatalogFuture<'a> {
        Box::pin(self.list(entry, env, observer))
    }
}

/// The one-entry manifest the hook runs in: no defaults, the entry as a
/// model hook in the main stack, pinned to the digest.
fn manifest_text(entry: &CatalogEntry) -> String {
    let hook = NewHook {
        name: ENTRY.to_owned(),
        kind: Some(HookKind::Model),
        ..entry.hook.clone()
    };
    let mut text = format!("{NEW_MANIFEST_HEADER}defaults = false\n{}", hook.to_toml());
    if let Some(digest) = &entry.sha256 {
        text.push_str(&format!("sha256 = \"{digest}\"\n"));
    }
    text
}

/// Caches in `cache_dir`; keeps the session's state in `scratch`, so it
/// leaves nothing behind.
fn overrides(cache_dir: &Path, scratch: &Path) -> PathOverrides {
    PathOverrides {
        cache_dir: Some(cache_dir.to_path_buf()),
        state_dir: Some(scratch.join("state")),
        ..PathOverrides::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw_data::PermissionRequest;
    use aw_data::manifest::SourceRef;

    #[test]
    fn the_entry_runs_alone_as_a_pinned_model_hook() {
        let mut config = toml::Table::new();
        config.insert("model".into(), "m".into());
        let entry = CatalogEntry {
            hook: NewHook {
                name: "model-openai".into(),
                kind: None,
                source: SourceRef::Path {
                    written: "/c/model.wasm".into(),
                    resolved: "/c/model.wasm".into(),
                },
                config,
                grants: vec![PermissionRequest::Http("api.openai.com:443".parse().unwrap())],
                add_dirs: None,
            },
            sha256: Some(Digest::of(b"x")),
        };
        let text = manifest_text(&entry);
        let manifest = Manifest::parse(SourceFile::new("/m/aw.toml", text.clone())).unwrap();
        assert!(!manifest.defaults);
        let [hook] = manifest.hooks.as_slice() else {
            panic!("one hook: {text}")
        };
        assert_eq!(hook.name, ENTRY);
        assert_eq!(hook.kinds, [HookKind::Model]);
        assert_eq!(hook.sha256, Some(Digest::of(b"x")));
        assert_eq!(hook.permissions.http.len(), 1);
    }
}
