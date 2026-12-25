//! `aw init` and first run: set up an agent by answering up to four
//! questions, and save it as a named manifest in the aw home.
//!
//! The model providers on offer are the `setup` presets of aw's starter
//! model components (copied into the published table at release, read from
//! the components themselves in a development build) and of a model
//! component given with `--model`. The models come from the chosen hook's
//! own `models` list, or its preset's when it cannot answer.

use std::path::PathBuf;

use aw_data::manifest::{FsMode, NEW_MANIFEST_HEADER, NewHook, SourceRef};
use aw_data::{
    AwHome, Components, FileAction, HookKind, ModelSetup, PathOverrides, PermissionRequest, ProcessEnv, STARTER_FILES,
    STARTER_MANIFEST, STARTER_MODELS, STARTER_PROJECT,
};
use aw_engine::{ComponentInfo, EngineCatalog, ModelCatalog};

use crate::cache::role_paths;
use crate::component::ComponentArg;
use crate::error::{AwError, display_path};
use crate::frontend::{Ask, Question, Status, StatusKind};
use crate::models::{ModelComponent, Readiness, check_key, may_list, offered_models, pick, pick_model};
use crate::prepare::registry_auth;

/// The manifest bare `aw` and `aw init` create in a release build; a dev
/// build creates [`aw_data::DEV_MANIFEST`].
pub use aw_data::DEFAULT_MANIFEST;

/// The questions `aw init` asks. A frontend that implements it can set up
/// an agent.
pub trait InitFrontend: Ask {}

/// One provider setup offers: a model component and one of its presets.
#[derive(Debug, Clone)]
struct Offer {
    /// How the manifest names the component.
    written: SourceRef,
    /// Where the catalog loads it from.
    component: ModelComponent,
    preset: ModelSetup,
    readiness: Readiness,
    /// Whether it came from `--model`; offered first.
    given: bool,
}

/// `aw init`, or the setup bare `aw` runs on first use, ready to run.
pub struct InitCommand {
    env: ProcessEnv,
    path: PathBuf,
    first_run: bool,
    components: Components,
    model: Option<ComponentArg>,
    overrides: PathOverrides,
    catalog: Box<dyn ModelCatalog>,
}

impl std::fmt::Debug for InitCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InitCommand")
            .field("path", &self.path)
            .field("first_run", &self.first_run)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// Builds an [`InitCommand`].
pub struct InitCommandBuilder {
    env: ProcessEnv,
    name: Option<String>,
    first_run: bool,
    components: Components,
    model: Option<String>,
    overrides: PathOverrides,
    catalog: Option<Box<dyn ModelCatalog>>,
}

impl std::fmt::Debug for InitCommandBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InitCommandBuilder")
            .field("name", &self.name)
            .field("first_run", &self.first_run)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// The agent setup saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Initialised {
    /// The manifest written.
    pub path: PathBuf,
}

/// What was chosen.
struct Choices {
    offer: Offer,
    model: String,
    files: bool,
    /// Whether the agent may change its own manifest.
    manifest: bool,
}

impl InitCommand {
    /// The environment it runs in and the manifest it uses.
    pub(crate) fn manifest_in(&self) -> (&ProcessEnv, &std::path::Path) {
        (&self.env, &self.path)
    }

    /// Starts building `aw init` in `env`.
    pub fn builder(env: ProcessEnv) -> InitCommandBuilder {
        InitCommandBuilder {
            components: Components::from_env(&env),
            env,
            name: None,
            first_run: false,
            model: None,
            overrides: PathOverrides::default(),
            catalog: None,
        }
    }

    /// Asks the questions, saves the manifest and checks that the chosen
    /// provider's key is set. Without a terminal, `aw init` takes the first
    /// provider and its recommended model and grants neither file access
    /// nor the manifest tools, since nobody agreed to them; first run fails
    /// instead.
    pub async fn run_with_frontend(self, frontend: &mut dyn InitFrontend) -> Result<Initialised, AwError> {
        if self.path.exists() {
            return Err(AwError::ManifestExists { path: self.path });
        }
        let interactive = frontend.interactive();
        if self.first_run && !interactive {
            return Err(AwError::FirstRunNeedsTerminal);
        }
        if self.first_run {
            frontend.status(Status {
                kind: StatusKind::Plain,
                subject: None,
                text: "Welcome to aw. Let's set up your first agent.".into(),
                detail: None,
            });
        }
        let offers = self.offers(frontend).await?;
        let choices = if interactive {
            self.ask(frontend, offers).await?
        } else {
            // Without a terminal nobody answered the questions, so the agent
            // gets no access to the files here and cannot change its
            // manifest: deny by default.
            let offer = offers.into_iter().next().ok_or(AwError::NoSetup {
                component: STARTER_MODELS.join(", "),
            })?;
            Choices {
                model: offer.preset.models.first().cloned().unwrap_or_default(),
                offer,
                files: false,
                manifest: false,
            }
        };
        let text = self.manifest(&choices)?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(AwError::io(FileAction::Create, dir))?;
        }
        aw_data::write_atomic(&self.path, text.as_bytes()).map_err(AwError::io(FileAction::Write, &self.path))?;
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: None,
            text: format!("Saved {}", display_path(&self.path, &self.env)),
            detail: None,
        });
        check_key(&choices.offer.preset, &self.env)?;
        Ok(Initialised { path: self.path })
    }

    /// Every preset on offer: `--model`'s first, then the ready ones.
    async fn offers(&self, frontend: &mut dyn InitFrontend) -> Result<Vec<Offer>, AwError> {
        let mut offers = Vec::new();
        if let Some(model) = &self.model {
            let paths = || role_paths(&self.env, &self.overrides);
            let loaded = model.load(&self.env, paths, frontend).await?;
            if !loaded.info.hooks.iter().any(|hook| hook.kind == HookKind::Model) {
                return Err(AwError::KindNotExported {
                    path: loaded.info.path.clone(),
                    kind: HookKind::Model,
                });
            }
            if loaded.info.metadata.setup.is_empty() {
                return Err(AwError::NoSetup {
                    component: model.written(),
                });
            }
            let written = model.source_ref();
            let component = ModelComponent {
                source: SourceRef::path(loaded.file.to_string_lossy(), std::path::Path::new("/")),
                sha256: Some(loaded.info.digest),
            };
            for preset in loaded.info.metadata.setup {
                offers.push(self.offer(written.clone(), component.clone(), preset, true));
            }
        }
        for name in STARTER_MODELS {
            let (source, sha256) = self.components.pinned(name);
            let presets = match (self.components.published_setup(name), self.components.local_file(name)) {
                // The table is checked against the components when aw is
                // built; a preset it cannot read is not offered.
                (Some(presets), _) => presets.unwrap_or_default(),
                (None, Some(file)) => ComponentInfo::read(&file)?.metadata.setup,
                (None, None) => Vec::new(),
            };
            let component = ModelComponent { source, sha256 };
            for preset in presets {
                offers.push(self.offer(self.components.starter(name), component.clone(), preset, false));
            }
        }
        offers.sort_by_key(|offer| (!offer.given, offer.readiness.rank()));
        Ok(offers)
    }

    fn offer(&self, written: SourceRef, component: ModelComponent, preset: ModelSetup, given: bool) -> Offer {
        Offer {
            readiness: Readiness::of(&preset, &self.env),
            written,
            component,
            preset,
            given,
        }
    }

    /// Asks the questions; a question with one possible answer is not asked.
    async fn ask(&self, frontend: &mut dyn InitFrontend, offers: Vec<Offer>) -> Result<Choices, AwError> {
        let offer = pick(
            frontend,
            "Model provider",
            offers,
            |offer| offer.preset.label.clone(),
            |_, offer| offer.readiness.note(),
        )
        .await?
        .ok_or(AwError::NoSetup {
            component: STARTER_MODELS.join(", "),
        })?;
        // A component given with `--model` brings its own preset, which
        // names the key and the host: ask before it is run with them. A
        // starter's preset is the release's.
        let list = !offer.given || may_list(frontend, offer.written.written(), &offer.preset, &self.env).await?;
        let models = if list {
            offered_models(
                frontend,
                self.catalog.as_ref(),
                &offer.component,
                &offer.preset,
                &self.env,
            )
            .await?
        } else {
            offer.preset.models.clone()
        };
        let model = pick_model(frontend, &offer.preset, models).await?;
        let files = frontend
            .ask(&Question::yes_no(
                "Let the agent read and edit files in the current directory, and in any you name with --add-dir",
                true,
            ))
            .await?
            == 0;
        let manifest = frontend
            .ask(&Question::yes_no(
                "Let the agent add hooks and change its own setup",
                false,
            ))
            .await?
            == 0;
        Ok(Choices {
            offer,
            model,
            files,
            manifest,
        })
    }

    /// The manifest for `choices`.
    fn manifest(&self, choices: &Choices) -> Result<String, AwError> {
        let preset = &choices.offer.preset;
        let mut hooks = vec![NewHook {
            name: "model".into(),
            kind: Some(HookKind::Model),
            source: choices.offer.written.clone(),
            config: preset.config(&choices.model, &self.env)?,
            grants: preset.grants(&self.env)?,
            add_dirs: None,
        }];
        if choices.files {
            hooks.push(NewHook {
                name: "fs".into(),
                kind: Some(HookKind::Tools),
                source: self.components.starter(STARTER_FILES),
                config: toml::Table::new(),
                // No guest path: the tools see the directory at its own
                // path, the one programs and the user see.
                grants: vec![PermissionRequest::Fs {
                    guest: None,
                    mode: FsMode::ReadWrite,
                }],
                add_dirs: Some(FsMode::ReadWrite),
            });
            // The project's own instructions, from a directory the user just
            // let the agent read; most have none, so a missing file is fine.
            hooks.push(NewHook {
                name: "project".into(),
                kind: None,
                source: self.components.starter(STARTER_PROJECT),
                config: toml::Table::from_iter([
                    ("file".to_string(), "AGENTS.md".into()),
                    ("required".to_string(), false.into()),
                ]),
                grants: vec![PermissionRequest::Fs {
                    guest: None,
                    mode: FsMode::ReadOnly,
                }],
                add_dirs: None,
            });
        }
        if choices.manifest {
            hooks.push(NewHook {
                name: "manifest".into(),
                kind: Some(HookKind::Tools),
                source: self.components.starter(STARTER_MANIFEST),
                config: toml::Table::new(),
                grants: vec![PermissionRequest::Manifest],
                add_dirs: None,
            });
        }
        Ok(hooks.iter().fold(NEW_MANIFEST_HEADER.to_string(), |mut text, hook| {
            text.push_str(&hook.to_toml());
            text
        }))
    }
}

impl InitCommandBuilder {
    /// Saves the agent as `manifests/<name>.toml` instead of
    /// `manifests/default.toml`.
    pub fn name(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }

    /// Runs as the setup of bare `aw` with no manifest: greets the user and
    /// needs a terminal.
    pub fn first_run(mut self, first_run: bool) -> Self {
        self.first_run = first_run;
        self
    }

    /// Also offers the presets of the model component at `source`, a file
    /// or registry source, first.
    pub fn model(mut self, source: Option<String>) -> Self {
        self.model = source;
        self
    }

    /// Keeps fetched and compiled components where `overrides` says.
    pub fn overrides(mut self, overrides: PathOverrides) -> Self {
        self.overrides = overrides;
        self
    }

    /// Takes the components setup offers from `components` instead of the
    /// release's.
    pub fn components(mut self, components: Components) -> Self {
        self.components = components;
        self
    }

    /// Asks model hooks for their models through `catalog` instead of
    /// running them in this engine.
    pub fn catalog(mut self, catalog: Box<dyn ModelCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// Checks the name and the model source, and finds where the manifest
    /// goes.
    pub fn build(self) -> Result<InitCommand, AwError> {
        let name = self
            .name
            .unwrap_or_else(|| aw_data::default_manifest_name(&self.env).to_string());
        if aw_data::manifest::validate_name(&name).is_err() {
            return Err(AwError::InvalidManifestName { name });
        }
        let model = self
            .model
            .as_deref()
            .map(|source| ComponentArg::parse(source, &self.env))
            .transpose()?;
        let home = AwHome::resolve(&self.env)?;
        let catalog = match self.catalog {
            Some(catalog) => catalog,
            None => {
                let paths = role_paths(&self.env, &self.overrides)?;
                Box::new(EngineCatalog::new(paths.cache_dir()).registry_auth(registry_auth(&self.env)?))
            }
        };
        Ok(InitCommand {
            path: home.manifest_path(&name),
            env: self.env,
            first_run: self.first_run,
            components: self.components,
            model,
            overrides: self.overrides,
            catalog,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use aw_data::{Manifest, SourceFile};
    use aw_engine::{CatalogEntry, CatalogError, CatalogFuture, FetchObserver, ListedModel};
    use futures::future::LocalBoxFuture;

    use super::*;
    use crate::frontend::{Frontend, Notice};

    /// Lists `models` for every hook, or fails, and records what it was
    /// asked.
    #[derive(Default)]
    struct Catalog {
        models: Option<Vec<&'static str>>,
        asked: Rc<RefCell<Vec<CatalogEntry>>>,
    }

    impl ModelCatalog for Catalog {
        fn models<'a>(
            &'a self,
            entry: &'a CatalogEntry,
            _: &'a ProcessEnv,
            _: &'a mut dyn FetchObserver,
        ) -> CatalogFuture<'a> {
            self.asked.borrow_mut().push(entry.clone());
            let answer = match &self.models {
                Some(models) => Ok(models
                    .iter()
                    .map(|id| ListedModel {
                        id: id.to_string(),
                        label: None,
                    })
                    .collect()),
                None => Err(CatalogError::Answered("could not connect to Ollama".into())),
            };
            Box::pin(async move { answer })
        }
    }

    /// Answers each question with its default, and records it. A question
    /// whose text starts with `yes_to`, when set, is answered yes.
    #[derive(Default)]
    struct Accepts {
        questions: Vec<Question>,
        warnings: Vec<String>,
        yes_to: Option<&'static str>,
        /// Nobody is at the terminal, so nothing may be asked.
        absent: bool,
    }

    impl Frontend for Accepts {
        fn status(&mut self, _: Status) {}
        fn notice(&mut self, notice: Notice) {
            if let Notice::Warning(text) = notice {
                self.warnings.push(text);
            }
        }
        fn print(&mut self, _: &str) {}
    }

    impl Ask for Accepts {
        fn interactive(&self) -> bool {
            !self.absent
        }

        fn ask<'a>(&'a mut self, question: &'a Question) -> LocalBoxFuture<'a, Result<usize, AwError>> {
            self.questions.push(question.clone());
            let yes = self.yes_to.is_some_and(|start| question.text.starts_with(start));
            Box::pin(std::future::ready(Ok(if yes { 0 } else { question.default })))
        }
    }

    impl InitFrontend for Accepts {}

    fn command(env: ProcessEnv, catalog: Catalog) -> InitCommand {
        InitCommand {
            env,
            path: PathBuf::from("/home/.aw/manifests/default.toml"),
            first_run: false,
            components: Components::Published,
            model: None,
            overrides: PathOverrides::default(),
            catalog: Box::new(catalog),
        }
    }

    fn block<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn labels(offers: &[Offer]) -> Vec<&str> {
        offers.iter().map(|offer| offer.preset.label.as_str()).collect()
    }

    #[test]
    fn presets_with_their_key_come_first_and_local_servers_last() {
        let init = command(ProcessEnv::new("/"), Catalog::default());
        let offers = block(init.offers(&mut Accepts::default())).unwrap();
        assert_eq!(labels(&offers), ["Anthropic", "OpenAI", "Ollama"]);
        assert_eq!(offers[2].readiness.note().as_deref(), Some("local, at localhost:11434"));
        let keyed = command(
            ProcessEnv::new("/").with_var("OPENAI_API_KEY", "sk"),
            Catalog::default(),
        );
        let offers = block(keyed.offers(&mut Accepts::default())).unwrap();
        assert_eq!(labels(&offers), ["OpenAI", "Anthropic", "Ollama"]);
        assert_eq!(offers[0].readiness.note().as_deref(), Some("OPENAI_API_KEY found"));
    }

    #[test]
    fn the_model_comes_from_the_hook_with_its_recommendation_first() {
        let env = ProcessEnv::new("/").with_var("ANTHROPIC_API_KEY", "sk");
        let catalog = Catalog {
            models: Some(vec!["claude-new-6", "claude-opus-5-5"]),
            ..Catalog::default()
        };
        let asked = Rc::clone(&catalog.asked);
        let init = command(env, catalog);
        let mut frontend = Accepts::default();
        let offers = block(init.offers(&mut frontend)).unwrap();
        let choices = block(init.ask(&mut frontend, offers)).unwrap();
        assert_eq!(choices.model, "claude-opus-5-5");
        let model_question = &frontend.questions[1];
        let listed: Vec<&str> = model_question
            .options
            .iter()
            .map(|answer| answer.label.as_str())
            .collect();
        assert_eq!(listed, ["claude-opus-5-5", "claude-new-6"]);
        let asked = asked.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].hook.grants.len(), 1, "the grants it would be written with");
    }

    #[test]
    fn a_component_given_with_model_is_run_to_list_models_only_after_a_yes() {
        let env = ProcessEnv::new("/").with_var("ANTHROPIC_API_KEY", "sk");
        let given = |init: &InitCommand| {
            // As `--model <source>` offers it: its preset is its own.
            let mut offers = block(init.offers(&mut Accepts::default())).unwrap();
            offers.truncate(1);
            offers[0].given = true;
            offers
        };
        let texts = |frontend: &Accepts| -> Vec<String> {
            frontend
                .questions
                .iter()
                .map(|question| question.text.clone())
                .collect()
        };
        const LIST: &str =
            "Let `aw:model-anthropic@0.2` list its models? It contacts api.anthropic.com:443 with $ANTHROPIC_API_KEY";

        // The default answer is no: the component is never run, and the
        // models offered are the ones its preset names.
        let catalog = Catalog {
            models: Some(vec!["claude-new-6"]),
            ..Catalog::default()
        };
        let asked = Rc::clone(&catalog.asked);
        let init = command(env.clone(), catalog);
        let mut frontend = Accepts::default();
        let choices = block(init.ask(&mut frontend, given(&init))).unwrap();
        assert_eq!(texts(&frontend)[0], LIST);
        assert_eq!(frontend.questions[0].default, 1, "no is the default");
        assert!(asked.borrow().is_empty(), "a no runs nothing");
        assert_eq!(choices.model, "claude-fable-5-2");
        assert_eq!(frontend.questions[1].options.len(), 4, "the preset's models");

        // A yes runs it.
        let catalog = Catalog {
            models: Some(vec!["claude-new-6"]),
            ..Catalog::default()
        };
        let asked = Rc::clone(&catalog.asked);
        let init = command(env, catalog);
        let mut frontend = Accepts {
            yes_to: Some("Let `aw:model-anthropic@0.2` list its models"),
            ..Accepts::default()
        };
        block(init.ask(&mut frontend, given(&init))).unwrap();
        assert_eq!(asked.borrow().len(), 1);

        // A starter component's preset is the release's: not asked about.
        let catalog = Catalog {
            models: Some(vec!["claude-new-6"]),
            ..Catalog::default()
        };
        let asked = Rc::clone(&catalog.asked);
        let init = command(ProcessEnv::new("/").with_var("ANTHROPIC_API_KEY", "sk"), catalog);
        let mut frontend = Accepts::default();
        let mut offers = block(init.offers(&mut frontend)).unwrap();
        offers.truncate(1);
        block(init.ask(&mut frontend, offers)).unwrap();
        assert!(!texts(&frontend).iter().any(|text| text.contains("list its models")));
        assert_eq!(asked.borrow().len(), 1);
    }

    #[test]
    fn a_hook_that_cannot_list_falls_back_to_its_presets_models() {
        let init = command(ProcessEnv::new("/"), Catalog::default());
        let mut frontend = Accepts::default();
        let ollama = block(init.offers(&mut frontend))
            .unwrap()
            .into_iter()
            .filter(|offer| offer.preset.id == "ollama")
            .collect();
        let choices = block(init.ask(&mut frontend, ollama)).unwrap();
        assert_eq!(choices.model, "qwen3:8b");
        assert_eq!(
            frontend.warnings,
            ["could not list Ollama's models: could not connect to Ollama; offering the models its setup suggests"]
        );
        let asked: Vec<_> = frontend
            .questions
            .iter()
            .map(|question| question.text.as_str())
            .collect();
        assert_eq!(
            asked,
            [
                "Model",
                "Let the agent read and edit files in the current directory, and in any you name with --add-dir",
                "Let the agent add hooks and change its own setup"
            ],
            "one provider is not asked about"
        );
    }

    #[test]
    fn a_missing_key_skips_the_hook_and_fails_after_saving() {
        let catalog = Catalog::default();
        let asked = Rc::clone(&catalog.asked);
        let init = command(ProcessEnv::new("/"), catalog);
        let mut frontend = Accepts::default();
        let offers = block(init.offers(&mut frontend)).unwrap();
        let choices = block(init.ask(&mut frontend, offers)).unwrap();
        assert_eq!(choices.model, "claude-fable-5-2");
        assert!(asked.borrow().is_empty());
        let error = check_key(&choices.offer.preset, &init.env).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Anthropic reads its API key from ANTHROPIC_API_KEY, which is not set"
        );
    }

    #[test]
    fn the_manifest_parses_and_grants_what_was_chosen() {
        let init = command(ProcessEnv::new("/"), Catalog::default());
        let anthropic = block(init.offers(&mut Accepts::default())).unwrap().remove(0);
        let text = init
            .manifest(&Choices {
                offer: anthropic.clone(),
                model: "claude-haiku-5-5".into(),
                files: true,
                manifest: true,
            })
            .unwrap();
        let manifest = Manifest::parse(SourceFile::new("/m/default.toml", text.clone())).unwrap();
        assert_eq!(manifest.hooks.len(), 4);
        assert!(
            text.contains(
                r#"config = { api_key = { env = "ANTHROPIC_API_KEY" }, base_url = "https://api.anthropic.com", model = "claude-haiku-5-5" }"#
            ),
            "{text}"
        );
        assert!(text.contains(r#"permissions = { http = ["api.anthropic.com:443"] }"#));
        assert!(text.contains(
            r#"permissions = { fs = [{ host = "{cwd}", mode = "rw" }, { host = "{add-dir}", mode = "rw" }] }"#
        ));
        assert!(text.contains(r#"source = "aw:model-anthropic@0.2""#), "{text}");
        assert!(text.contains(r#"source = "aw:tools-fs@0.2""#), "{text}");
        assert!(
            text.contains(
                "[[hook]]\nname = \"project\"\nsource = \"aw:context-system@0.2\"\nconfig = { file = \"AGENTS.md\", required = false }\npermissions = { fs = [{ host = \"{cwd}\", mode = \"ro\" }] }\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "[[hook]]\nname = \"manifest\"\nkind = \"tools\"\nsource = \"aw:tools-manifest@0.2\"\npermissions = { manifest = true }\n"
            ),
            "{text}"
        );
        let without = init
            .manifest(&Choices {
                offer: anthropic,
                model: "claude-opus-5-5".into(),
                files: false,
                manifest: false,
            })
            .unwrap();
        assert!(!without.contains("fs"));
        assert!(!without.contains("add-dir"));
        assert!(!without.contains("AGENTS.md"));
        assert!(!without.contains("context-system"));
        assert!(!without.contains("tools-manifest"));
    }

    #[test]
    fn the_project_instructions_come_with_file_access_and_never_without_a_terminal() {
        let home = tempfile::tempdir().unwrap();
        let saved = |name: &str, frontend: &mut Accepts| {
            let env = ProcessEnv::new("/").with_var("ANTHROPIC_API_KEY", "sk");
            let init = InitCommand {
                path: home.path().join(name),
                ..command(env, Catalog::default())
            };
            let path = block(init.run_with_frontend(frontend)).unwrap().path;
            std::fs::read_to_string(path).unwrap()
        };
        let project = "name = \"project\"";
        let mut asked = Accepts::default();
        let text = saved("asked.toml", &mut asked);
        assert!(text.contains(project), "{text}");
        assert!(
            asked
                .questions
                .iter()
                .all(|question| !question.text.contains("AGENTS.md"))
        );
        let mut absent = Accepts {
            absent: true,
            ..Accepts::default()
        };
        let text = saved("absent.toml", &mut absent);
        assert!(!text.contains(project), "{text}");
        assert!(absent.questions.is_empty());
    }

    #[test]
    fn an_ollama_manifest_needs_no_key_and_follows_ollama_host() {
        let env = ProcessEnv::new("/").with_var("OLLAMA_HOST", "gpu:9000");
        let init = command(env, Catalog::default());
        let ollama = block(init.offers(&mut Accepts::default()))
            .unwrap()
            .into_iter()
            .find(|offer| offer.preset.id == "ollama")
            .unwrap();
        let text = init
            .manifest(&Choices {
                offer: ollama,
                model: "qwen3:8b".into(),
                files: false,
                manifest: false,
            })
            .unwrap();
        Manifest::parse(SourceFile::new("/m/default.toml", text.clone())).unwrap();
        assert!(text.contains(r#"source = "aw:model-openai@0.2""#), "{text}");
        assert!(
            text.contains(r#"config = { base_url = "http://gpu:9000/v1", model = "qwen3:8b", provider = "ollama" }"#),
            "{text}"
        );
        assert!(
            text.contains(r#"permissions = { http = ["gpu:9000"], schemes = ["http"] }"#),
            "{text}"
        );
    }

    #[test]
    fn an_invalid_endpoint_variable_is_a_designed_error() {
        let init = command(
            ProcessEnv::new("/").with_var("OLLAMA_HOST", "ftp://x"),
            Catalog::default(),
        );
        let ollama = block(init.offers(&mut Accepts::default()))
            .unwrap()
            .into_iter()
            .find(|offer| offer.preset.id == "ollama")
            .unwrap();
        let error = init
            .manifest(&Choices {
                offer: ollama,
                model: "qwen3:8b".into(),
                files: false,
                manifest: false,
            })
            .unwrap_err();
        assert_eq!(error.code(), "AW0130");
    }
}
