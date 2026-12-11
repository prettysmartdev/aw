//! `aw init` and first run: set up an agent by answering up to three
//! questions, and save it as a named manifest in the aw home.

use std::path::PathBuf;

use aw_data::manifest::{FsMode, NEW_MANIFEST_HEADER, NewHook};
use aw_data::{AwHome, Defaults, HookKind, PermissionRequest, ProcessEnv};

use crate::error::{AwError, display_path};
use crate::frontend::{Answer, Ask, Question, Status, StatusKind};

/// The manifest bare `aw` and `aw init` create.
pub const DEFAULT_MANIFEST: &str = "default";

/// A model provider setup can configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    /// Its name, as listed.
    pub name: &'static str,
    /// The variable its API key is read from.
    pub key_var: &'static str,
    /// The models offered, the recommended one first.
    pub models: &'static [&'static str],
    /// The model hook's component file.
    component: &'static str,
    /// The host and port it calls.
    http: &'static str,
}

/// The providers setup offers, in the order listed when none has its key
/// set.
pub const PROVIDERS: &[Provider] = &[Provider {
    name: "Anthropic",
    key_var: "ANTHROPIC_API_KEY",
    models: &[
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ],
    component: "aw_model_anthropic.wasm",
    http: "api.anthropic.com:443",
}];

/// The file tools' component file.
const FS_COMPONENT: &str = "aw_tools_fs.wasm";

/// Where the file tools see the current directory.
const FS_GUEST: &str = "/work";

/// `aw init`, or the setup bare `aw` runs on first use, ready to run.
#[derive(Debug)]
pub struct InitCommand {
    env: ProcessEnv,
    path: PathBuf,
    first_run: bool,
    components: PathBuf,
}

/// Builds an [`InitCommand`].
#[derive(Debug)]
pub struct InitCommandBuilder {
    env: ProcessEnv,
    name: Option<String>,
    first_run: bool,
    components: PathBuf,
}

/// The agent setup saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Initialised {
    /// The manifest written.
    pub path: PathBuf,
}

/// What was chosen.
struct Choices {
    provider: &'static Provider,
    model: &'static str,
    files: bool,
}

impl InitCommand {
    /// Starts building `aw init` in `env`.
    pub fn builder(env: ProcessEnv) -> InitCommandBuilder {
        InitCommandBuilder {
            env,
            name: None,
            first_run: false,
            components: Defaults::builtin_dir(),
        }
    }

    /// Asks the questions, saves the manifest and checks that the chosen
    /// provider's key is set. Without a terminal, `aw init` takes every
    /// default; first run fails instead.
    pub fn run_with_frontend(self, frontend: &mut dyn Ask) -> Result<Initialised, AwError> {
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
        let choices = if interactive {
            ask(frontend, &self.env)?
        } else {
            Choices {
                provider: listed(&self.env)[0],
                model: listed(&self.env)[0].models[0],
                files: true,
            }
        };
        let text = self.manifest(&choices);
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(AwError::io("create", dir))?;
        }
        aw_data::write_atomic(&self.path, text.as_bytes()).map_err(AwError::io("write", &self.path))?;
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: None,
            text: format!("Saved {}", display_path(&self.path, &self.env)),
            detail: None,
        });
        if self.env.var(choices.provider.key_var).is_none() {
            return Err(AwError::MissingKey {
                provider: choices.provider.name,
                var: choices.provider.key_var,
            });
        }
        Ok(Initialised { path: self.path })
    }

    /// The manifest for `choices`.
    fn manifest(&self, choices: &Choices) -> String {
        let dir = std::fs::canonicalize(&self.components).unwrap_or_else(|_| self.components.clone());
        let path = |file: &str| dir.join(file).to_string_lossy().into_owned();
        let mut config = toml::Table::new();
        config.insert("model".into(), choices.model.into());
        let mut key = toml::Table::new();
        key.insert("env".into(), choices.provider.key_var.into());
        config.insert("api_key".into(), toml::Value::Table(key));
        let mut hooks = vec![NewHook {
            name: "model".into(),
            kind: HookKind::Model,
            path: path(choices.provider.component),
            config,
            grants: http(choices.provider.http).into_iter().collect(),
        }];
        if choices.files {
            hooks.push(NewHook {
                name: "fs".into(),
                kind: HookKind::Tools,
                path: path(FS_COMPONENT),
                config: toml::Table::new(),
                grants: vec![PermissionRequest::Fs {
                    guest: FS_GUEST.into(),
                    mode: FsMode::ReadWrite,
                }],
            });
        }
        hooks.iter().fold(NEW_MANIFEST_HEADER.to_string(), |mut text, hook| {
            text.push_str(&hook.to_toml());
            text
        })
    }
}

/// An `http` grant for `authority`, which the provider table keeps valid.
fn http(authority: &str) -> Option<PermissionRequest> {
    authority.parse().ok().map(PermissionRequest::Http)
}

/// The providers, those with their key set first.
fn listed(env: &ProcessEnv) -> Vec<&'static Provider> {
    let mut providers: Vec<&Provider> = PROVIDERS.iter().collect();
    providers.sort_by_key(|provider| env.var(provider.key_var).is_none());
    providers
}

/// Asks the questions; a question with one possible answer is not asked.
fn ask(frontend: &mut dyn Ask, env: &ProcessEnv) -> Result<Choices, AwError> {
    let providers = listed(env);
    let provider = match providers.as_slice() {
        [only] => *only,
        _ => {
            let options = providers
                .iter()
                .map(|provider| Answer {
                    label: provider.name.into(),
                    note: env.var(provider.key_var).map(|_| format!("{} found", provider.key_var)),
                })
                .collect();
            let picked = frontend.ask(&Question {
                text: "Model provider".into(),
                options,
                default: 0,
            })?;
            providers.get(picked).copied().unwrap_or(providers[0])
        }
    };
    let options = provider
        .models
        .iter()
        .enumerate()
        .map(|(index, model)| Answer {
            label: (*model).into(),
            note: (index == 0).then(|| "recommended".into()),
        })
        .collect();
    let model = frontend.ask(&Question {
        text: "Model".into(),
        options,
        default: 0,
    })?;
    let files = frontend.ask(&Question::yes_no(
        "Let the agent read and edit files in the current directory",
        true,
    ))? == 0;
    Ok(Choices {
        provider,
        model: provider.models.get(model).copied().unwrap_or(provider.models[0]),
        files,
    })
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

    /// Points the manifest at components in `dir` instead of the ones built
    /// into aw.
    pub fn components(mut self, dir: PathBuf) -> Self {
        self.components = dir;
        self
    }

    /// Finds where the manifest goes.
    pub fn build(self) -> Result<InitCommand, AwError> {
        let name = self.name.unwrap_or_else(|| DEFAULT_MANIFEST.to_string());
        if aw_data::manifest::validate_name(&name).is_err() {
            return Err(AwError::InvalidManifestName { name });
        }
        let home = AwHome::resolve(&self.env)?;
        Ok(InitCommand {
            path: home.manifest_path(&name),
            env: self.env,
            first_run: self.first_run,
            components: self.components,
        })
    }
}

#[cfg(test)]
mod tests {
    use aw_data::{Manifest, SourceFile};

    use super::*;

    #[test]
    fn providers_with_a_key_come_first_and_every_entry_is_valid() {
        let env = ProcessEnv::new("/");
        assert_eq!(listed(&env)[0].name, "Anthropic");
        for provider in PROVIDERS {
            assert!(http(provider.http).is_some(), "{}", provider.name);
            assert!(!provider.models.is_empty());
        }
    }

    #[test]
    fn the_manifest_parses_and_grants_what_was_chosen() {
        let command = InitCommand {
            env: ProcessEnv::new("/"),
            path: PathBuf::from("/home/.aw/manifests/default.toml"),
            first_run: false,
            components: PathBuf::from("/c"),
        };
        let text = command.manifest(&Choices {
            provider: &PROVIDERS[0],
            model: "claude-haiku-5-5",
            files: true,
        });
        let manifest = Manifest::parse(SourceFile::new("/m/default.toml", text.clone())).unwrap();
        assert_eq!(manifest.hooks.len(), 2);
        assert!(text.contains(r#"config = { api_key = { env = "ANTHROPIC_API_KEY" }, model = "claude-haiku-5-5" }"#));
        assert!(text.contains(r#"permissions = { http = ["api.anthropic.com:443"] }"#));
        assert!(text.contains(r#"permissions = { fs = [{ guest = "/work", host = "{cwd}", mode = "rw" }] }"#));
        let without = command.manifest(&Choices {
            provider: &PROVIDERS[0],
            model: "claude-opus-5-5",
            files: false,
        });
        assert!(!without.contains("fs"));
    }
}
