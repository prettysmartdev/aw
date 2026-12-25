//! `aw add`: add a component to a manifest as a hook.

use std::path::{Path, PathBuf};

use aw_data::manifest::{Edit, ManifestLock, NewHook, SourceRef, validate_name};
use aw_data::{
    AwHome, FileAction, HookKind, Links, LocatedManifest, Lockfile, Manifest, ManifestError, ManifestLocator,
    ModelSetup, PermissionRequest, ProcessEnv, RolePaths, lock_path, merged_names,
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
    target: ManifestTarget,
    located: LocatedManifest,
    kind: Option<HookKind>,
    name: String,
    grant_requested: bool,
    catalog: Option<Box<dyn ModelCatalog>>,
}

impl std::fmt::Debug for AddCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddCommand")
            .field("source", &self.source)
            .field("manifest", &self.located.path)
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
        (&self.env, &self.located.path)
    }

    /// Starts building `aw add <source>` in `env`, where `source` is a
    /// component file or a registry source such as `aw:tools-fs@0.2`.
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
        let added = Manifest::parse(aw_data::SourceFile::new(&self.located.path, text.clone()))
            .map_err(|error| name_taken(error, &hook.name, &self.located.path))?;
        merged_names(&added, &aw_data::Defaults::builtin(&self.env))
            .map_err(|error| name_taken(error, &hook.name, &self.located.path))?;
        Ok(text)
    }

    /// Fetches a registry component, adds the hook, pins its component and
    /// grants the permissions it asks for that the user accepts. A model
    /// hook with setup presets is set up from the one picked: its config,
    /// with the model picked from those the hook lists, and the grants it
    /// needs, offered for consent.
    pub async fn run_with_frontend(self, frontend: &mut dyn AddFrontend) -> Result<Added, AwError> {
        let manifest = Manifest::load(&self.located.path)?;
        let paths = RolePaths::resolve(
            &self.home,
            &self.target.overrides,
            &self.env,
            &manifest.paths,
            &manifest.log,
        );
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
                add_dirs: None,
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
            grant_key(frontend, &name, key, self.grant_requested, &mut config).await?;
        }
        let mut grants = Vec::new();
        for request in requests {
            if self.grant_requested || ask_grant(frontend, &name, &request).await? {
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
            add_dirs: None,
        };
        // The file may have changed since it was first read, while the user
        // was asked or a component fetched: the hook is added to the file as
        // it is now, which no other aw edits meanwhile.
        let _lock = ManifestLock::try_acquire(&self.located.path)
            .map_err(AwError::io(FileAction::Lock, &self.located.path))?
            .ok_or_else(|| AwError::ManifestConflict {
                path: self.located.path.clone(),
                held: true,
            })?;
        let manifest = Manifest::load(&self.located.path)?;
        let text = self.added(&manifest, &hook)?;
        // Before the manifest is written: a lock that cannot be read must
        // not leave the new entry behind unpinned.
        let lock_path = lock_path(&self.located.path);
        let mut lock = Lockfile::load(&lock_path)?;
        let links = Links::of_manifest(self.target.needs_approval(&self.located, &manifest, &self.home));
        aw_data::rewrite_atomic(&self.located.path, text.as_bytes(), links)
            .map_err(AwError::io(FileAction::Write, &self.located.path))?;
        lock.set(&hook.name, hook.source.written(), info.digest);
        lock.save(&lock_path, links)?;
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
                display_path(&self.located.path, &self.env)
            ),
            detail: Some(format!("sha256:{}, granted {granted}", info.digest.short())),
        });
        if let Some((preset, _)) = &setup {
            check_key(preset, &self.env)?;
        }
        Ok(Added {
            hook,
            manifest: self.located.path,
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
            true => {
                pick(
                    frontend,
                    "Model provider",
                    presets,
                    |preset| preset.label.clone(),
                    |_, preset| Readiness::of(preset, &self.env).note(),
                )
                .await?
            }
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
                let models = if may_list(frontend, &self.source.written(), &preset, &self.env).await? {
                    offered_models(frontend, catalog, component, &preset, &self.env).await?
                } else {
                    preset.models.clone()
                };
                pick_model(frontend, &preset, models).await?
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

/// Asks whether `hook` may read the variable its preset's `key` names,
/// unless `yes` grants what is asked. Not granted, and without a person to
/// ask, the key leaves `config` and a warning says how to grant it.
async fn grant_key(
    frontend: &mut dyn Ask,
    hook: &str,
    key: &aw_data::SetupKey,
    yes: bool,
    config: &mut toml::Table,
) -> Result<(), AwError> {
    let granted = yes || {
        frontend.interactive()
            && frontend
                .ask(&Question::yes_no(
                    format!(
                        "Let `{hook}` read ${} as its `{}`",
                        aw_data::visible(&key.env),
                        aw_data::visible(&key.config)
                    ),
                    false,
                ))
                .await?
                == 0
    };
    if !granted {
        config.remove(&key.config);
        frontend.notice(Notice::Warning(format!(
            "`{hook}` asks to read ${}, which was not granted; grant it with `aw add --yes` or set `{}` in its config",
            aw_data::visible(&key.env),
            aw_data::visible(&key.config)
        )));
    }
    Ok(())
}

/// Asks whether to grant `request`; without a person to ask, it is not
/// granted.
async fn ask_grant(frontend: &mut dyn Ask, hook: &str, request: &PermissionRequest) -> Result<bool, AwError> {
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
    Ok(frontend.ask(&question).await? == 0)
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
            target: self.target,
            located,
            kind: self.kind,
            name,
            grant_requested: self.grant_requested,
            catalog: self.catalog,
        })
    }
}

#[cfg(test)]
mod tests {
    use aw_data::ComponentMetadata;
    use futures::executor::block_on;
    use futures::future::LocalBoxFuture;

    use super::*;
    use crate::frontend::Frontend;

    /// Answers every question with `answer` when there is a person to ask,
    /// and records the questions and the warnings.
    struct Answers {
        answer: Option<usize>,
        questions: Vec<Question>,
        warnings: Vec<String>,
    }

    impl Answers {
        fn new(answer: Option<usize>) -> Self {
            Self {
                answer,
                questions: Vec::new(),
                warnings: Vec::new(),
            }
        }
    }

    impl Frontend for Answers {
        fn status(&mut self, _: Status) {}

        fn notice(&mut self, notice: Notice) {
            if let Notice::Warning(text) = notice {
                self.warnings.push(text);
            }
        }

        fn print(&mut self, _: &str) {}
    }

    impl Ask for Answers {
        fn interactive(&self) -> bool {
            self.answer.is_some()
        }

        fn ask<'a>(&'a mut self, question: &'a Question) -> LocalBoxFuture<'a, Result<usize, AwError>> {
            self.questions.push(question.clone());
            Box::pin(std::future::ready(Ok(self.answer.unwrap_or(question.default))))
        }
    }

    fn acme() -> ModelSetup {
        ComponentMetadata::parse_setup(
            r#"[{"id": "acme", "label": "Acme", "model": "model", "models": ["a-1"],
            "key": {"env": "ACME_KEY", "config": "api_key"},
            "endpoint": {"config": "base_url", "default": "https://api.acme.example"}}]"#,
        )
        .unwrap()
        .remove(0)
    }

    #[test]
    fn a_presets_key_variable_is_written_only_after_a_yes() {
        let preset = acme();
        let key = preset.key.as_ref().unwrap();
        let env = ProcessEnv::new("/").with_var("ACME_KEY", "secret");
        let config = || preset.config("a-1", &env).unwrap();
        const WARNING: &str = "`acme` asks to read $ACME_KEY, which was not granted; grant it with `aw add --yes` or set `api_key` in its config";

        // Yes: the config keeps the reference to the variable.
        let mut frontend = Answers::new(Some(0));
        let mut written = config();
        block_on(grant_key(&mut frontend, "acme", key, false, &mut written)).unwrap();
        assert_eq!(frontend.questions.len(), 1);
        assert_eq!(frontend.questions[0].text, "Let `acme` read $ACME_KEY as its `api_key`");
        assert_eq!(frontend.questions[0].default, 1, "no is the default");
        assert!(written.contains_key("api_key"));
        assert!(frontend.warnings.is_empty());

        // No: the key is not written, and a warning says how to grant it.
        let mut frontend = Answers::new(Some(1));
        let mut written = config();
        block_on(grant_key(&mut frontend, "acme", key, false, &mut written)).unwrap();
        assert_eq!(frontend.questions.len(), 1);
        assert!(!written.contains_key("api_key"));
        assert!(written.contains_key("model"), "the rest of the config stays");
        assert_eq!(frontend.warnings, [WARNING]);

        // Nobody to ask: not granted, and nothing is asked.
        let mut frontend = Answers::new(None);
        let mut written = config();
        block_on(grant_key(&mut frontend, "acme", key, false, &mut written)).unwrap();
        assert!(frontend.questions.is_empty());
        assert!(!written.contains_key("api_key"));
        assert_eq!(frontend.warnings, [WARNING]);

        // `--yes` grants it without a question.
        let mut frontend = Answers::new(None);
        let mut written = config();
        block_on(grant_key(&mut frontend, "acme", key, true, &mut written)).unwrap();
        assert!(frontend.questions.is_empty() && frontend.warnings.is_empty());
        assert!(written.contains_key("api_key"));
    }

    #[test]
    fn an_fs_request_is_asked_as_the_current_directory_it_grants() {
        use aw_data::manifest::FsMode;
        let ask = |request: &PermissionRequest, answer: Option<usize>| {
            let mut frontend = Answers::new(answer);
            let granted = block_on(ask_grant(&mut frontend, "files", request)).unwrap();
            (granted, frontend.questions)
        };
        // The component names where it sees the directory, never which
        // directory: the question says what is really granted.
        let seen = PermissionRequest::Fs {
            guest: Some("/work\u{1b}[2K".to_string()),
            mode: FsMode::ReadWrite,
        };
        let (granted, questions) = ask(&seen, Some(0));
        assert!(granted);
        assert_eq!(
            questions[0].text,
            "Grant `files` read-write access to the current directory, seen as /work\\u{1b}[2K"
        );
        assert_eq!(questions[0].default, 1, "no is the default");
        let plain = PermissionRequest::Fs {
            guest: None,
            mode: FsMode::ReadOnly,
        };
        let (granted, questions) = ask(&plain, Some(1));
        assert!(!granted);
        assert_eq!(
            questions[0].text,
            "Grant `files` read-only access to the current directory"
        );
        // Nobody to ask: not granted, not asked.
        let (granted, questions) = ask(&plain, None);
        assert!(!granted && questions.is_empty());
    }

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
