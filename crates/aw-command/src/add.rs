//! `aw add`: add a component to a manifest as a hook.

use std::path::{Path, PathBuf};

use aw_data::manifest::{Edit, NewHook, SourceRef, validate_name};
use aw_data::{
    AwHome, HookKind, Lockfile, Manifest, ManifestError, ManifestLocator, ModelSetup, PathOverrides, PermissionRequest,
    ProcessEnv, RolePaths, lock_path, merged_names,
};
use aw_engine::{ComponentInfo, EngineCatalog, ModelCatalog};

use crate::component::ComponentArg;
use crate::error::{AwError, display_path};
use crate::frontend::{Ask, Notice, Question, Status, StatusKind};
use crate::models::{ModelComponent, Readiness, check_key, may_list, offered_models, pick, pick_model};
use crate::prepare::registry_auth;
use crate::target::ManifestTarget;

/// The questions `aw add` asks: which setup preset and model, and which
/// permissions to grant. A frontend that implements it can add hooks.
pub trait AddFrontend: Ask {}

/// `aw add`, ready to run.
pub struct AddCommand {
    env: ProcessEnv,
    home: AwHome,
    source: ComponentArg,
    overrides: PathOverrides,
    manifest: PathBuf,
    kind: Option<HookKind>,
    name: String,
    grant_requested: bool,
    catalog: Option<Box<dyn ModelCatalog>>,
}

impl std::fmt::Debug for AddCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddCommand")
            .field("source", &self.source)
            .field("manifest", &self.manifest)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Builds an [`AddCommand`].
pub struct AddCommandBuilder {
    env: ProcessEnv,
    source: String,
    target: ManifestTarget,
    kind: Option<HookKind>,
    name: Option<String>,
    grant_requested: bool,
    catalog: Option<Box<dyn ModelCatalog>>,
}

impl std::fmt::Debug for AddCommandBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddCommandBuilder")
            .field("source", &self.source)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// What `aw add` added.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    /// The new entry.
    pub hook: NewHook,
    /// The manifest it was added to.
    pub manifest: PathBuf,
}

impl AddCommand {
    /// The environment it runs in and the manifest it uses.
    pub(crate) fn manifest_in(&self) -> (&ProcessEnv, &std::path::Path) {
        (&self.env, &self.manifest)
    }

    /// Starts building `aw add <source>` in `env`, where `source` is a
    /// component file or a registry source such as `aw:tools-fs@0.1`.
    pub fn builder(env: ProcessEnv, source: &str) -> AddCommandBuilder {
        AddCommandBuilder {
            source: source.to_string(),
            env,
            target: ManifestTarget::default(),
            kind: None,
            name: None,
            grant_requested: false,
            catalog: None,
        }
    }

    /// The manifest's text with `hook` added after its other hooks, its
    /// comments and layout kept, checked: a name the manifest, its plugins
    /// or its defaults already use is [`AwError::HookExists`].
    fn added(&self, manifest: &Manifest, hook: &NewHook) -> Result<String, AwError> {
        let text = aw_data::manifest::edit(
            manifest.file(),
            &[Edit::AddHook {
                toml: hook.to_toml(),
                position: None,
            }],
            &[],
        )?
        .text;
        let added = Manifest::parse(aw_data::SourceFile::new(&self.manifest, text.clone()))
            .map_err(|error| name_taken(error, &hook.name, &self.manifest))?;
        merged_names(&added, &aw_data::Defaults::builtin(&self.env))
            .map_err(|error| name_taken(error, &hook.name, &self.manifest))?;
        Ok(text)
    }

    /// Fetches a registry component, adds the hook, pins its component and
    /// grants the permissions it asks for that the user accepts. A model
    /// hook with setup presets is set up from the one picked: its config,
    /// with the model picked from those the hook lists, and the grants it
    /// needs, offered for consent.
    pub async fn run_with_frontend(self, frontend: &mut dyn AddFrontend) -> Result<Added, AwError> {
        let manifest = Manifest::load(&self.manifest)?;
        let paths = RolePaths::resolve(&self.home, &self.overrides, &self.env, &manifest.paths, &manifest.log);
        let loaded = self.source.load(&self.env, || Ok(paths.clone()), frontend).await?;
        let info = loaded.info;
        let kinds = joined_kinds(&info, self.kind)?;
        let name = self.name.clone();
        let source = match &self.source {
            ComponentArg::File(path) => SourceRef::path(written_path(path, manifest.dir()), manifest.dir()),
            ComponentArg::Registry { written, reference } => SourceRef::Oci {
                written: written.clone(),
                reference: reference.clone(),
            },
        };
        // A name already taken fails before any question is asked.
        self.added(
            &manifest,
            &NewHook {
                name: name.clone(),
                kind: self.kind,
                source: source.clone(),
                config: toml::Table::new(),
                grants: Vec::new(),
            },
        )?;
        let setup = match kinds.contains(&HookKind::Model) && !info.metadata.setup.is_empty() {
            true => {
                let component = ModelComponent {
                    source: SourceRef::path(loaded.file.to_string_lossy(), Path::new("/")),
                    sha256: Some(info.digest),
                };
                let engine;
                let catalog: &dyn ModelCatalog = match &self.catalog {
                    Some(catalog) => catalog.as_ref(),
                    None => {
                        engine = EngineCatalog::new(paths.cache_dir()).registry_auth(registry_auth(&self.env)?);
                        &engine
                    }
                };
                Some(
                    self.set_up(frontend, catalog, &component, info.metadata.setup.clone())
                        .await?,
                )
            }
            false => None,
        };
        let (mut config, requests) = match &setup {
            Some((preset, model)) => (
                preset.config(model, &self.env)?,
                requested(&info, Some(preset), &self.env)?,
            ),
            None => (toml::Table::new(), requested(&info, None, &self.env)?),
        };
        // Reading a variable is a grant like any other: the preset that
        // names it is the component's own.
        if let Some(key) = setup.as_ref().and_then(|(preset, _)| preset.key.as_ref()) {
            let granted = self.grant_requested || {
                frontend.interactive()
                    && frontend.ask(&Question::yes_no(
                        format!(
                            "Let `{name}` read ${} as its `{}`",
                            aw_data::visible(&key.env),
                            aw_data::visible(&key.config)
                        ),
                        false,
                    ))? == 0
            };
            if !granted {
                config.remove(&key.config);
                frontend.notice(Notice::Warning(format!(
                    "`{name}` asks to read ${}, which was not granted; grant it with `aw add --yes` or set `{}` in its config",
                    aw_data::visible(&key.env),
                    aw_data::visible(&key.config)
                )));
            }
        }
        let mut grants = Vec::new();
        for request in requests {
            if self.grant_requested || ask_grant(frontend, &name, &request)? {
                grants.push(request);
            } else {
                frontend.notice(Notice::Warning(format!(
                    "`{name}` asks for {request}, which was not granted; grant it with `aw add --yes` or in its permissions"
                )));
            }
        }
        let hook = NewHook {
            name,
            kind: self.kind,
            source,
            config,
            grants,
        };
        let text = self.added(&manifest, &hook)?;
        aw_data::write_atomic(&self.manifest, text.as_bytes()).map_err(AwError::io("write", &self.manifest))?;
        let lock_path = lock_path(&self.manifest);
        let mut lock = Lockfile::load(&lock_path)?;
        lock.set(&hook.name, hook.source.written(), info.digest);
        lock.save(&lock_path)?;
        let granted = if hook.grants.is_empty() {
            "no permissions".to_string()
        } else {
            hook.grants
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(hook.name.clone()),
            text: format!(
                "added as {} hook to {}",
                kinds_phrase(&kinds),
                display_path(&self.manifest, &self.env)
            ),
            detail: Some(format!("sha256:{}, granted {granted}", info.digest.short())),
        });
        if let Some((preset, _)) = &setup {
            check_key(preset, &self.env)?;
        }
        Ok(Added {
            hook,
            manifest: self.manifest,
        })
    }

    /// Picks the setup preset and the model.
    async fn set_up(
        &self,
        frontend: &mut dyn AddFrontend,
        catalog: &dyn ModelCatalog,
        component: &ModelComponent,
        mut presets: Vec<ModelSetup>,
    ) -> Result<(ModelSetup, String), AwError> {
        presets.sort_by_key(|preset| Readiness::of(preset, &self.env).rank());
        let interactive = frontend.interactive();
        let preset = match interactive {
            true => pick(
                frontend,
                "Model provider",
                presets,
                |preset| preset.label.clone(),
                |_, preset| Readiness::of(preset, &self.env).note(),
            )?,
            false => presets.into_iter().next(),
        }
        .ok_or_else(|| AwError::NoSetup {
            component: self.source.written(),
        })?;
        let model = match interactive {
            true => {
                // The preset is the component's own: it names the variable
                // and the host, so running it to list models is asked about
                // first (`security.md` rule 19).
                let models = if may_list(frontend, &self.source.written(), &preset, &self.env)? {
                    offered_models(frontend, catalog, component, &preset, &self.env).await?
                } else {
                    preset.models.clone()
                };
                pick_model(frontend, &preset, models)?
            }
            false => preset.models.first().cloned().unwrap_or_default(),
        };
        Ok((preset, model))
    }
}

/// What the hook asks to be granted: its component's requests, with a
/// model preset's network grants in place of the component's own.
fn requested(
    info: &ComponentInfo,
    preset: Option<&ModelSetup>,
    env: &ProcessEnv,
) -> Result<Vec<PermissionRequest>, AwError> {
    let Some(preset) = preset else {
        return Ok(info.metadata.permissions.clone());
    };
    let mut requests = preset.grants(env)?;
    for request in &info.metadata.permissions {
        if !matches!(request, PermissionRequest::Http(_)) && !requests.contains(request) {
            requests.push(request.clone());
        }
    }
    Ok(requests)
}

/// A name the manifest already runs, from parsing or merging it with the
/// new entry, as the error `aw add` gives for it.
fn name_taken(error: ManifestError, name: &str, manifest: &Path) -> AwError {
    match error {
        ManifestError::NameTaken { .. } | ManifestError::DuplicateName { .. } => AwError::HookExists {
            name: name.to_string(),
            manifest: manifest.to_path_buf(),
        },
        error => error.into(),
    }
}

/// Asks whether to grant `request`; without a person to ask, it is not
/// granted.
fn ask_grant(frontend: &mut dyn Ask, hook: &str, request: &PermissionRequest) -> Result<bool, AwError> {
    if !frontend.interactive() {
        return Ok(false);
    }
    // An fs request names where the component sees the directory; what is
    // granted is the directory aw runs in, so the question says that.
    let text = match request {
        PermissionRequest::Fs { guest, mode } => {
            let mode = match mode {
                aw_data::manifest::FsMode::ReadOnly => "read-only",
                aw_data::manifest::FsMode::ReadWrite => "read-write",
            };
            let seen = guest
                .as_ref()
                .map(|guest| format!(", seen as {}", aw_data::visible(guest)))
                .unwrap_or_default();
            format!("Grant `{hook}` {mode} access to the current directory{seen}")
        }
        request => format!("Grant `{hook}` {request}"),
    };
    let question = Question::yes_no(text, false);
    Ok(frontend.ask(&question)? == 0)
}

/// The kinds the hook will join: the one `kind` narrows it to, else every
/// kind the component exports.
fn joined_kinds(info: &ComponentInfo, kind: Option<HookKind>) -> Result<Vec<HookKind>, AwError> {
    let exported: Vec<HookKind> = info.hooks.iter().map(|hook| hook.kind).collect();
    match kind {
        Some(kind) if exported.contains(&kind) => Ok(vec![kind]),
        Some(kind) => Err(AwError::KindNotExported {
            path: info.path.clone(),
            kind,
        }),
        None if exported.is_empty() && !info.commands => Err(AwError::NoHookExport {
            path: info.path.clone(),
        }),
        None => Ok(exported),
    }
}

/// `a gate`, `an output and prompt`, `a model, tools and gate`.
fn kinds_phrase(kinds: &[HookKind]) -> String {
    let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
    let listed = match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let article = if listed.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {listed}")
}

/// `source` as the manifest should name it: relative when it is under the
/// manifest's directory, else absolute.
fn written_path(source: &Path, manifest_dir: &Path) -> String {
    let source = std::fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let dir = std::fs::canonicalize(manifest_dir).unwrap_or_else(|_| manifest_dir.to_path_buf());
    match source.strip_prefix(&dir) {
        Ok(relative) => relative.to_string_lossy().into_owned(),
        Err(_) => source.to_string_lossy().into_owned(),
    }
}

impl AddCommandBuilder {
    /// Adds to the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Narrows the hook to `kind`; by default it joins every kind its
    /// component exports.
    pub fn kind(mut self, kind: Option<HookKind>) -> Self {
        self.kind = kind;
        self
    }

    /// Names the hook `name` instead of after the file.
    pub fn name(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }

    /// Grants everything the component asks for without asking.
    pub fn grant_requested(mut self, grant: bool) -> Self {
        self.grant_requested = grant;
        self
    }

    /// Asks model hooks for their models through `catalog` instead of
    /// running them in this engine.
    pub fn catalog(mut self, catalog: Box<dyn ModelCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// Checks the source and the hook's name, and finds the manifest to add
    /// to.
    pub fn build(self) -> Result<AddCommand, AwError> {
        let source = ComponentArg::parse(&self.source, &self.env)?;
        let name = self.name.unwrap_or_else(|| source.default_name());
        if validate_name(&name).is_err() {
            return Err(AwError::InvalidHookName { name });
        }
        let home = AwHome::resolve(&self.env)?;
        let located = ManifestLocator::new()
            .path(self.target.path.clone())
            .name(self.target.name.clone())
            .locate(&self.env, &home)?;
        Ok(AddCommand {
            env: self.env,
            home,
            source,
            overrides: self.target.overrides,
            manifest: located.path,
            kind: self.kind,
            name,
            grant_requested: self.grant_requested,
            catalog: self.catalog,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_read_as_a_phrase() {
        assert_eq!(kinds_phrase(&[HookKind::Gate]), "a gate");
        assert_eq!(
            kinds_phrase(&[HookKind::Output, HookKind::Prompt]),
            "an output and prompt"
        );
        assert_eq!(
            kinds_phrase(&[HookKind::Model, HookKind::Tools, HookKind::Gate]),
            "a model, tools and gate"
        );
    }

    #[test]
    fn paths_under_the_manifest_stay_relative() {
        let dir = tempfile::tempdir().unwrap();
        let component = dir.path().join("hooks").join("a.wasm");
        std::fs::create_dir_all(component.parent().unwrap()).unwrap();
        std::fs::write(&component, b"").unwrap();
        assert_eq!(written_path(&component, dir.path()), "hooks/a.wasm");
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(written_path(&component, elsewhere.path()).ends_with("hooks/a.wasm"));
        assert!(Path::new(&written_path(&component, elsewhere.path())).is_absolute());
    }
}
