//! Choosing and resolving the manifest a command works on.

use std::path::PathBuf;

use aw_data::{
    AddedDirs, AwHome, Defaults, LocatedManifest, Manifest, ManifestLocator, PathOverrides, ProcessEnv,
    ResolvedManifest, UnsetVariables,
};

use crate::catalogue::{ArgId, FlagId, Invocation};
use crate::error::AwError;

/// Which manifest a command works on, and where its files go.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManifestTarget {
    /// `-m, --manifest`.
    pub path: Option<PathBuf>,
    /// A named manifest in the aw home.
    pub name: Option<String>,
    /// Whether `path` or `name` is not the user's choice now, so the
    /// manifest needs approval like one aw picked up itself: the manifest
    /// of a session that is resumed, as its record says.
    pub needs_approval: bool,
    /// The directory that counts as the manifest's own when a change of it
    /// is classified, when that is not the file's: the one a fork's source
    /// is in, for the session that made the fork.
    pub directory: Option<PathBuf>,
    /// Role directories moved by flags.
    pub overrides: PathOverrides,
    /// `--add-dir`: the directories the user gives this run, for the hooks
    /// whose entries opt in with `{add-dir}`. Part of the target, so every
    /// manifest a session resolves (at the start, for a reload, for an edit,
    /// to compare with what was approved) gets the same list.
    pub add_dirs: AddedDirs,
}

/// What a target's manifest is resolved with, besides the environment.
#[derive(Debug, Clone)]
pub(crate) struct ResolveInputs {
    /// The default hooks below the manifest.
    pub(crate) defaults: Defaults,
    /// Text to resolve in place of the manifest file's: what the file would
    /// load as if it held it.
    pub(crate) text: Option<String>,
    /// How references to unset variables are treated. Only a command that
    /// starts no hook may have them reported.
    pub(crate) unset: UnsetVariables,
}

impl ResolveInputs {
    /// The manifest file as it is, over `defaults`, every variable it reads
    /// required.
    pub(crate) fn new(defaults: Defaults) -> Self {
        Self {
            defaults,
            text: None,
            unset: UnsetVariables::Required,
        }
    }

    /// Resolves `text` as the manifest file's contents.
    pub(crate) fn text(mut self, text: String) -> Self {
        self.text = Some(text);
        self
    }

    /// Keeps references to unset variables as unset, for a command that
    /// starts no hook: `aw check`, `aw update` and `aw trust`.
    pub(crate) fn report_unset(mut self) -> Self {
        self.unset = UnsetVariables::Reported;
        self
    }
}

impl ManifestTarget {
    /// The manifest `invocation` selects. Fails when `--add-dir` names what
    /// is not a directory.
    pub(crate) fn from_invocation(invocation: &Invocation, env: &ProcessEnv) -> Result<Self, AwError> {
        let path = |flag| invocation.text(flag).map(|text| env.absolute(text));
        Ok(Self {
            path: path(FlagId::Manifest),
            name: invocation.args.get(&ArgId::ManifestName).cloned(),
            needs_approval: false,
            directory: None,
            overrides: PathOverrides {
                state_dir: path(FlagId::StateDir),
                data_dir: path(FlagId::DataDir),
                cache_dir: path(FlagId::CacheDir),
                log_file: path(FlagId::LogFile),
            },
            add_dirs: AddedDirs::resolve(invocation.texts(FlagId::AddDir), env)?,
        })
    }

    /// Finds, loads and resolves the manifest with the release's defaults.
    pub fn resolve(&self, env: &ProcessEnv) -> Result<ResolvedManifest, AwError> {
        self.resolve_with(env, Defaults::builtin(env))
    }

    /// Finds, loads and resolves the manifest with `defaults`.
    pub fn resolve_with(&self, env: &ProcessEnv, defaults: Defaults) -> Result<ResolvedManifest, AwError> {
        self.resolve_from(env, ResolveInputs::new(defaults))
    }

    /// Finds, loads and resolves the manifest as `inputs` say.
    pub(crate) fn resolve_from(&self, env: &ProcessEnv, inputs: ResolveInputs) -> Result<ResolvedManifest, AwError> {
        let home = AwHome::resolve(env)?;
        let located = ManifestLocator::new()
            .path(self.path.clone())
            .name(self.name.clone())
            .locate(env, &home)?;
        let manifest = match inputs.text {
            Some(text) => Manifest::parse(aw_data::SourceFile::new(&located.path, text))?,
            None => Manifest::load(&located.path)?,
        };
        let needs_approval = self.needs_approval(&located, &manifest, &home);
        let directory = self.directory.clone().unwrap_or_else(|| manifest.dir().to_path_buf());
        Ok(ResolvedManifest::builder(manifest, env, &home)
            .directory(directory)
            .defaults(inputs.defaults)
            .unset_variables(inputs.unset)
            .overrides(self.overrides.clone())
            .add_dirs(self.add_dirs.clone())
            .name(located.name)
            .needs_approval(needs_approval)
            .build()?)
    }

    /// Whether `manifest`, found as `located`, needs the user's approval.
    pub(crate) fn needs_approval(&self, located: &LocatedManifest, manifest: &Manifest, home: &AwHome) -> bool {
        // A fork is a named manifest, but one made from a manifest that was
        // approved before it ran may still depend on files that manifest's
        // project controls. The record it was given keeps it checked.
        let checked_fork =
            || manifest.forked_from.is_some() && aw_data::TrustStore::new(home).has_record(&located.path);
        located.needs_approval || self.needs_approval || checked_fork()
    }
}
