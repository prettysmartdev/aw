//! `aw init` and first run: set up an agent by answering up to three
//! questions, and save it as a named manifest in the aw home.

use std::path::PathBuf;

use aw_data::manifest::{FsMode, NEW_MANIFEST_HEADER, NewHook};
use aw_data::{AwHome, Components, HookKind, PermissionRequest, ProcessEnv};

use crate::error::{AwError, display_path};
use crate::frontend::{Answer, Ask, Question, Status, StatusKind};

/// The manifest bare `aw` and `aw init` create.
pub const DEFAULT_MANIFEST: &str = "default";

/// A model provider setup can configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    /// Its name, as listed.
    pub name: &'static str,
    /// The variable its API key is read from; `None` for a local server.
    pub key_var: Option<&'static str>,
    /// The models offered, the recommended one first. A local server
    /// offers the models it has instead, when it has any.
    pub models: &'static [&'static str],
    /// The model hook's component, such as `model-anthropic`.
    component: &'static str,
    /// Where it is: `host:port`, granted to the model hook.
    address: Where,
}

/// Where a provider is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Where {
    /// A hosted API at this `host:port`, reached with HTTPS.
    Hosted(&'static str),
    /// An Ollama server on this machine, offered only when it answers.
    Ollama,
}

/// The providers setup offers, in the order listed when none is ready.
pub const PROVIDERS: &[Provider] = &[
    Provider {
        name: "Anthropic",
        key_var: Some("ANTHROPIC_API_KEY"),
        models: &[
            "claude-fable-5-2",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        ],
        component: "model-anthropic",
        address: Where::Hosted("api.anthropic.com:443"),
    },
    Provider {
        name: "OpenAI",
        key_var: Some("OPENAI_API_KEY"),
        models: &["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"],
        component: "model-openai",
        address: Where::Hosted("api.openai.com:443"),
    },
    Provider {
        name: "Ollama",
        key_var: None,
        models: &["qwen3:8b", "llama3.1:8b"],
        component: "model-openai",
        address: Where::Ollama,
    },
];

/// Where Ollama listens unless `OLLAMA_HOST` says otherwise.
const OLLAMA_ADDRESS: &str = "localhost:11434";

/// Finds the models of a model server running on this machine.
pub trait LocalModels: std::fmt::Debug {
    /// The models the Ollama server at `address` (`host:port`) has, or
    /// `None` when nothing answers there.
    fn ollama(&self, address: &str) -> Option<Vec<String>>;
}

/// Asks the server itself, waiting a moment at most.
#[derive(Debug, Clone, Copy, Default)]
pub struct Probe;

impl LocalModels for Probe {
    fn ollama(&self, address: &str) -> Option<Vec<String>> {
        use std::io::{Read, Write};
        use std::net::{TcpStream, ToSocketAddrs};
        use std::time::Duration;

        let wait = Duration::from_millis(300);
        let target = address.to_socket_addrs().ok()?.next()?;
        let mut stream = TcpStream::connect_timeout(&target, wait).ok()?;
        stream.set_read_timeout(Some(wait * 3)).ok()?;
        let request = format!("GET /api/tags HTTP/1.0\r\nHost: {address}\r\n\r\n");
        stream.write_all(request.as_bytes()).ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).ok()?;
        let (head, body) = response.split_once("\r\n\r\n")?;
        if !head.starts_with("HTTP/1.") || !head.split_whitespace().nth(1).is_some_and(|status| status == "200") {
            return None;
        }
        let tags: serde_json::Value = serde_json::from_str(body).ok()?;
        Some(
            tags["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|model| model["name"].as_str().map(str::to_string))
                .collect(),
        )
    }
}

/// A provider as setup offers it: whether it is ready, and the models.
#[derive(Debug, Clone)]
struct Offer {
    provider: &'static Provider,
    /// Why it is ready to use, shown beside it; `None` when it is not.
    ready: Option<String>,
    models: Vec<String>,
    /// The `host:port` it is reached at.
    address: String,
}

impl Offer {
    /// `provider`, or `None` for a local server that is not running.
    fn of(provider: &'static Provider, env: &ProcessEnv, local: &dyn LocalModels) -> Option<Self> {
        let listed = || provider.models.iter().map(|model| model.to_string()).collect();
        match provider.address {
            Where::Hosted(address) => Some(Self {
                provider,
                ready: provider
                    .key_var
                    .filter(|var| env.var(var).is_some())
                    .map(|var| format!("{var} found")),
                models: listed(),
                address: address.to_string(),
            }),
            Where::Ollama => {
                let address = ollama_address(env);
                let installed = local.ollama(&address)?;
                Some(Self {
                    provider,
                    ready: Some(format!("running on {address}")),
                    models: if installed.is_empty() { listed() } else { installed },
                    address,
                })
            }
        }
    }
}

impl Offer {
    /// The first hosted provider, not ready: what setup offers when there
    /// is nothing else, which the provider table rules out.
    fn fallback() -> Self {
        let provider = &PROVIDERS[0];
        Self {
            provider,
            ready: None,
            models: provider.models.iter().map(|model| model.to_string()).collect(),
            address: match provider.address {
                Where::Hosted(address) => address.to_string(),
                Where::Ollama => OLLAMA_ADDRESS.to_string(),
            },
        }
    }
}

/// Where Ollama listens: `OLLAMA_HOST`, as Ollama reads it, else its
/// default.
fn ollama_address(env: &ProcessEnv) -> String {
    let Some(host) = env.var("OLLAMA_HOST") else {
        return OLLAMA_ADDRESS.to_string();
    };
    let host = host
        .split_once("://")
        .map_or(host, |(_, rest)| rest)
        .trim_end_matches('/');
    if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:11434")
    }
}

/// The file tools' component.
const FS_COMPONENT: &str = "tools-fs";

/// Where the file tools see the current directory.
const FS_GUEST: &str = "/work";

/// `aw init`, or the setup bare `aw` runs on first use, ready to run.
#[derive(Debug)]
pub struct InitCommand {
    env: ProcessEnv,
    path: PathBuf,
    first_run: bool,
    components: Components,
    local: Box<dyn LocalModels>,
}

/// Builds an [`InitCommand`].
#[derive(Debug)]
pub struct InitCommandBuilder {
    env: ProcessEnv,
    name: Option<String>,
    first_run: bool,
    components: Components,
    local: Box<dyn LocalModels>,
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
}

impl InitCommand {
    /// Starts building `aw init` in `env`.
    pub fn builder(env: ProcessEnv) -> InitCommandBuilder {
        InitCommandBuilder {
            components: Components::from_env(&env),
            env,
            name: None,
            first_run: false,
            local: Box::new(Probe),
        }
    }

    /// Asks the questions, saves the manifest and checks that the chosen
    /// provider's key is set. Without a terminal, `aw init` takes the
    /// default provider and model and grants no file access, since nobody
    /// agreed to it; first run fails instead.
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
        let offers = offers(&self.env, self.local.as_ref());
        let choices = if interactive {
            ask(frontend, offers)?
        } else {
            // Without a terminal nobody answered the question, so the agent
            // gets no access to the files here: deny by default.
            let offer = offers.into_iter().next().unwrap_or_else(Offer::fallback);
            Choices {
                model: offer.models.first().cloned().unwrap_or_default(),
                offer,
                files: false,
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
        let provider = choices.offer.provider;
        if let Some(var) = provider.key_var.filter(|var| self.env.var(var).is_none()) {
            return Err(AwError::MissingKey {
                provider: provider.name,
                var,
            });
        }
        Ok(Initialised { path: self.path })
    }

    /// The manifest for `choices`.
    fn manifest(&self, choices: &Choices) -> String {
        let provider = choices.offer.provider;
        let mut config = toml::Table::new();
        config.insert("model".into(), choices.model.clone().into());
        if let Some(var) = provider.key_var {
            let mut key = toml::Table::new();
            key.insert("env".into(), var.into());
            config.insert("api_key".into(), toml::Value::Table(key));
        }
        if provider.address == Where::Ollama {
            config.insert("base_url".into(), format!("http://{}/v1", choices.offer.address).into());
        }
        let mut hooks = vec![NewHook {
            name: "model".into(),
            kind: Some(HookKind::Model),
            source: self.components.starter(provider.component),
            config,
            grants: http(&choices.offer.address).into_iter().collect(),
        }];
        if choices.files {
            hooks.push(NewHook {
                name: "fs".into(),
                kind: Some(HookKind::Tools),
                source: self.components.starter(FS_COMPONENT),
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

/// The providers on offer, those ready to use first.
fn offers(env: &ProcessEnv, local: &dyn LocalModels) -> Vec<Offer> {
    let mut offers: Vec<Offer> = PROVIDERS
        .iter()
        .filter_map(|provider| Offer::of(provider, env, local))
        .collect();
    offers.sort_by_key(|offer| offer.ready.is_none());
    offers
}

/// Asks the questions; a question with one possible answer is not asked.
fn ask(frontend: &mut dyn Ask, offers: Vec<Offer>) -> Result<Choices, AwError> {
    let offer = pick(
        frontend,
        "Model provider",
        offers,
        |offer| offer.provider.name.to_string(),
        |_, offer| offer.ready.clone(),
    )?
    .unwrap_or_else(Offer::fallback);
    let model = pick(
        frontend,
        "Model",
        offer.models.clone(),
        |model| model.clone(),
        |index, _| (index == 0).then(|| "recommended".into()),
    )?
    .unwrap_or_default();
    let files = frontend.ask(&Question::yes_no(
        "Let the agent read and edit files in the current directory",
        true,
    ))? == 0;
    Ok(Choices { offer, model, files })
}

/// The option of `options` the user picks, without asking when there is
/// only one; `None` when there are none.
fn pick<T>(
    frontend: &mut dyn Ask,
    text: &str,
    mut options: Vec<T>,
    label: impl Fn(&T) -> String,
    note: impl Fn(usize, &T) -> Option<String>,
) -> Result<Option<T>, AwError> {
    if options.len() < 2 {
        return Ok(options.pop());
    }
    let answers = options
        .iter()
        .enumerate()
        .map(|(index, option)| Answer {
            label: label(option),
            note: note(index, option),
        })
        .collect();
    let picked = frontend.ask(&Question {
        text: text.into(),
        options: answers,
        default: 0,
    })?;
    let picked = picked.min(options.len() - 1);
    Ok(Some(options.swap_remove(picked)))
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

    /// Finds local model servers with `local` instead of asking them.
    pub fn local_models(mut self, local: Box<dyn LocalModels>) -> Self {
        self.local = local;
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
            local: self.local,
        })
    }
}

#[cfg(test)]
mod tests {
    use aw_data::{Manifest, SourceFile};

    use super::*;
    use crate::frontend::{Frontend, Notice, Status};

    /// A machine where Ollama answers with `models`, or does not run.
    #[derive(Debug)]
    struct Local(Option<Vec<&'static str>>);

    impl LocalModels for Local {
        fn ollama(&self, address: &str) -> Option<Vec<String>> {
            assert_eq!(address, "localhost:11434");
            self.0
                .as_ref()
                .map(|models| models.iter().map(|model| model.to_string()).collect())
        }
    }

    /// Answers each question with its default, and records it.
    #[derive(Default)]
    struct Accepts(Vec<Question>);

    impl Frontend for Accepts {
        fn status(&mut self, _: Status) {}
        fn notice(&mut self, _: Notice) {}
        fn print(&mut self, _: &str) {}
    }

    impl Ask for Accepts {
        fn interactive(&self) -> bool {
            true
        }

        fn ask(&mut self, question: &Question) -> Result<usize, AwError> {
            self.0.push(question.clone());
            Ok(question.default)
        }
    }

    fn names(offers: &[Offer]) -> Vec<&str> {
        offers.iter().map(|offer| offer.provider.name).collect()
    }

    #[test]
    fn ready_providers_come_first_and_ollama_only_when_it_runs() {
        let env = ProcessEnv::new("/");
        assert_eq!(names(&offers(&env, &Local(None))), ["Anthropic", "OpenAI"]);
        let keyed = env.clone().with_var("OPENAI_API_KEY", "sk");
        let offered = offers(&keyed, &Local(Some(vec!["qwen3:8b"])));
        assert_eq!(names(&offered), ["OpenAI", "Ollama", "Anthropic"]);
        assert_eq!(offered[0].ready.as_deref(), Some("OPENAI_API_KEY found"));
        assert_eq!(offered[1].ready.as_deref(), Some("running on localhost:11434"));
        assert_eq!(offered[1].models, ["qwen3:8b"]);
        let empty = offers(&env, &Local(Some(vec![])));
        assert_eq!(
            empty[0].models,
            ["qwen3:8b", "llama3.1:8b"],
            "suggested when none is installed"
        );
    }

    #[test]
    fn a_question_with_one_answer_is_not_asked() {
        let offer = offers(&ProcessEnv::new("/"), &Local(Some(vec!["qwen3:8b"])))
            .into_iter()
            .find(|offer| offer.provider.name == "Ollama")
            .unwrap();
        let mut frontend = Accepts::default();
        let choices = ask(&mut frontend, vec![offer]).unwrap();
        assert_eq!(choices.model, "qwen3:8b");
        let asked: Vec<_> = frontend.0.iter().map(|question| question.text.as_str()).collect();
        assert_eq!(asked, ["Let the agent read and edit files in the current directory"]);
    }

    #[test]
    fn the_probe_reads_installed_models_and_hears_silence() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0; 1];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                request.push(byte[0]);
            }
            let body = r#"{"models":[{"name":"qwen3:8b"},{"name":"llama3.1:8b"}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
        });
        assert_eq!(Probe.ollama(&address).unwrap(), ["qwen3:8b", "llama3.1:8b"]);
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .to_string();
        assert_eq!(Probe.ollama(&closed), None);
    }

    #[test]
    fn ollama_host_moves_the_server() {
        let env = |host: &str| ProcessEnv::new("/").with_var("OLLAMA_HOST", host);
        assert_eq!(ollama_address(&ProcessEnv::new("/")), "localhost:11434");
        assert_eq!(ollama_address(&env("0.0.0.0")), "0.0.0.0:11434");
        assert_eq!(ollama_address(&env("http://gpu:9000/")), "gpu:9000");
    }

    #[test]
    fn every_hosted_provider_is_valid() {
        for provider in PROVIDERS {
            assert!(!provider.models.is_empty(), "{}", provider.name);
            if let Where::Hosted(address) = provider.address {
                assert!(http(address).is_some(), "{}", provider.name);
            }
        }
    }

    fn command() -> InitCommand {
        InitCommand {
            env: ProcessEnv::new("/"),
            path: PathBuf::from("/home/.aw/manifests/default.toml"),
            first_run: false,
            components: Components::Published,
            local: Box::new(Local(None)),
        }
    }

    #[test]
    fn the_manifest_parses_and_grants_what_was_chosen() {
        let anthropic = offers(&ProcessEnv::new("/"), &Local(None)).remove(0);
        let text = command().manifest(&Choices {
            offer: anthropic.clone(),
            model: "claude-haiku-5-5".into(),
            files: true,
        });
        let manifest = Manifest::parse(SourceFile::new("/m/default.toml", text.clone())).unwrap();
        assert_eq!(manifest.hooks.len(), 2);
        assert!(text.contains(r#"config = { api_key = { env = "ANTHROPIC_API_KEY" }, model = "claude-haiku-5-5" }"#));
        assert!(text.contains(r#"permissions = { http = ["api.anthropic.com:443"] }"#));
        assert!(text.contains(r#"permissions = { fs = [{ guest = "/work", host = "{cwd}", mode = "rw" }] }"#));
        assert!(text.contains(r#"source = "aw:model-anthropic@0.1""#), "{text}");
        assert!(text.contains(r#"source = "aw:tools-fs@0.1""#), "{text}");
        let without = command().manifest(&Choices {
            offer: anthropic,
            model: "claude-opus-5-5".into(),
            files: false,
        });
        assert!(!without.contains("fs"));
    }

    #[test]
    fn an_ollama_manifest_needs_no_key() {
        let ollama = offers(&ProcessEnv::new("/"), &Local(Some(vec!["qwen3:8b"]))).remove(0);
        let text = command().manifest(&Choices {
            offer: ollama,
            model: "qwen3:8b".into(),
            files: false,
        });
        Manifest::parse(SourceFile::new("/m/default.toml", text.clone())).unwrap();
        assert!(text.contains(r#"source = "aw:model-openai@0.1""#), "{text}");
        assert!(
            text.contains(r#"config = { base_url = "http://localhost:11434/v1", model = "qwen3:8b" }"#),
            "{text}"
        );
        assert!(
            text.contains(r#"permissions = { http = ["localhost:11434"] }"#),
            "{text}"
        );
    }
}
