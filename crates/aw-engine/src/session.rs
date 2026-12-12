//! A session: the linked hooks of one manifest, run by its driver.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use aw_data::{HookKind, ProcessEnv, ResolvedManifest, SettingError, Settings, StackName, session};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::bindings::types::{HookError, Message};
use crate::commands::{Builtin, Registry, TurnBoundary};
use crate::component_store::Prepared;
use crate::ends::{StackEnds, TerminalDefaults};
use crate::error::{Denial, EngineError, FailureReason, HookFailure, HookRef};
use crate::graph::Graph;
use crate::host::{ConversationStore, LogRecord, LogSink, NoTerminal, StateStore, StatusBoard, Terminal};
use crate::live::{LiveHook, LiveHooks};
use crate::runtime::Runtime;
use crate::sandbox::Services;

/// Something that happened while a session ran, for the frontend to show.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// A log record at or above the stderr level.
    Log(LogRecord),
    /// A hook used a capability it was not granted. The call failed and the
    /// session went on.
    Denied(Denial),
    /// A hook other than the driver trapped or broke a limit. The call failed
    /// and the session went on with a fresh instance of the hook.
    HookFailed(HookFailure),
    /// A slash command, or a change it asked for, did not happen. The
    /// session went on as it was.
    Rejected(Rejection),
}

/// Why a slash command, or the change it asked for, did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rejection {
    /// A setting's name or value was refused; nothing changed.
    Setting(SettingError),
    /// A hook could not be re-created with its changed settings at the
    /// turn boundary. It runs on with its old instance and settings.
    Recreate {
        /// The hook.
        hook: HookRef,
        /// Why its new instance could not be made.
        reason: FailureReason,
    },
    /// A hook's command failed.
    Command {
        /// The hook whose command it is.
        hook: String,
        /// The command, without `/`.
        command: String,
        /// What the hook said, or how it failed.
        message: String,
    },
    /// Several hooks have a command of this name, and `[aw.aliases]`
    /// picks none.
    Ambiguous {
        /// The command, without `/`.
        command: String,
        /// The hooks that have it.
        hooks: Vec<String>,
    },
}

impl std::error::Error for Rejection {}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rejection::Setting(error) => error.fmt(f),
            Rejection::Recreate { hook, reason } => write!(
                f,
                "hook {hook} could not start with its new settings: it {reason}, so it keeps its old ones"
            ),
            Rejection::Command { hook, command, message } => write!(f, "/{command} of hook `{hook}` failed: {message}"),
            Rejection::Ambiguous { command, hooks } => {
                let qualified: Vec<String> = hooks.iter().map(|hook| format!("/{hook}:{command}")).collect();
                write!(
                    f,
                    "/{command} is a command of {}; type {}",
                    hooks.join(" and "),
                    qualified.join(" or ")
                )
            }
        }
    }
}

/// Shows what happens in a session.
pub trait SessionFrontend {
    /// Called for each event, in order, while the session runs.
    fn event(&mut self, event: SessionEvent);
}

/// Ignores every event.
impl SessionFrontend for () {
    fn event(&mut self, _event: SessionEvent) {}
}

/// A session, linked and ready to run.
pub struct Session {
    id: String,
    driver: Option<HookRef>,
    graph: Graph,
    services: Arc<Services>,
    events: mpsc::UnboundedReceiver<SessionEvent>,
    aborts: mpsc::UnboundedReceiver<EngineError>,
    session_dir: PathBuf,
}

/// How a session that ran to completion ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOutcome {
    /// The session's id.
    pub id: String,
    /// Its directory: each hook's `aw:host/state` values and the
    /// conversation, laid out as `aw_data::session` describes.
    pub session_dir: PathBuf,
    /// Its log file, which exists only if something was logged.
    pub log_file: PathBuf,
}

/// Builds a [`Session`].
pub struct SessionBuilder<'a> {
    runtime: &'a Runtime,
    manifest: &'a ResolvedManifest,
    prepared: &'a Prepared,
    env: &'a ProcessEnv,
    terminal: Arc<dyn Terminal>,
    ends: Arc<dyn StackEnds>,
    conversation: Vec<Message>,
    settings: Option<Settings>,
}

impl Session {
    /// Starts building a session of `manifest`, whose components `prepared`
    /// holds.
    pub fn builder<'a>(
        runtime: &'a Runtime,
        manifest: &'a ResolvedManifest,
        prepared: &'a Prepared,
        env: &'a ProcessEnv,
    ) -> SessionBuilder<'a> {
        SessionBuilder {
            runtime,
            manifest,
            prepared,
            env,
            terminal: Arc::new(NoTerminal),
            ends: Arc::new(TerminalDefaults),
            conversation: Vec::new(),
            settings: None,
        }
    }

    /// Where changed settings wait for the next turn boundary. Re-creating
    /// a hook there with new config keeps its state and the conversation.
    pub fn boundary(&self) -> Arc<TurnBoundary> {
        Arc::clone(&self.services.registry.boundary)
    }

    /// The session's settings, with every value set so far.
    pub fn settings(&self) -> Settings {
        self.services.registry.settings()
    }

    /// The session's id, a UUIDv7.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Starts every hook without running the driver, so the caller can call
    /// hooks directly, as the hook test harness does.
    pub fn start(self) -> LiveHooks {
        let mut tasks = JoinSet::new();
        let handles = self.graph.spawn(&mut tasks);
        LiveHooks::new(
            handles,
            tasks,
            self.events,
            self.aborts,
            self.session_dir,
            self.services,
        )
    }

    /// Runs the driver to completion, passing events to `frontend` as they
    /// happen.
    pub async fn run_with_frontend(self, frontend: &mut dyn SessionFrontend) -> Result<SessionOutcome, EngineError> {
        let Session {
            id,
            driver,
            graph,
            services,
            mut events,
            mut aborts,
            session_dir,
        } = self;
        let driver = driver.ok_or(EngineError::NoDriver)?;
        let mut tasks = JoinSet::new();
        let mut handles = graph.spawn(&mut tasks);
        let handle = handles
            .remove(&driver.name)
            .map(LiveHook::new)
            .ok_or(EngineError::NoDriver)?;
        let run = handle.run();
        tokio::pin!(run);
        let result = loop {
            tokio::select! {
                biased;
                Some(event) = events.recv() => dispatch(frontend, &driver, event),
                Some(error) = aborts.recv() => break Err(error),
                result = &mut run => break Ok(result),
            }
        };
        tasks.shutdown().await;
        if !services.status.lines().is_empty() {
            services.terminal.status(Vec::new());
        }
        while let Ok(event) = events.try_recv() {
            dispatch(frontend, &driver, event);
        }
        match result? {
            Ok(Ok(())) => Ok(SessionOutcome {
                id,
                session_dir,
                log_file: services.log.path().clone(),
            }),
            Ok(Err(error)) => Err(EngineError::DriverFailed {
                hook: driver,
                message: describe(&error),
            }),
            Err(failure) => Err(EngineError::HookFailed(failure)),
        }
    }
}

/// Passes `event` on, except the driver's own failure, which ends the session
/// as its error.
fn dispatch(frontend: &mut dyn SessionFrontend, driver: &HookRef, event: SessionEvent) {
    if let SessionEvent::HookFailed(failure) = &event
        && failure.hook == *driver
    {
        return;
    }
    frontend.event(event);
}

impl SessionBuilder<'_> {
    /// Gives hooks `terminal` through `aw:host/terminal`. Without one, hooks
    /// read no input, their writes are dropped and nobody can answer them.
    pub fn terminal(mut self, terminal: Arc<dyn Terminal>) -> Self {
        self.terminal = terminal;
        self
    }

    /// Answers calls that reach the end of a stack with `ends` instead of
    /// the terminal defaults.
    pub fn ends(mut self, ends: Arc<dyn StackEnds>) -> Self {
        self.ends = ends;
        self
    }

    /// Starts the conversation with `messages` instead of none.
    pub fn conversation(mut self, messages: Vec<Message>) -> Self {
        self.conversation = messages;
        self
    }

    /// Runs with `settings`, whose flag values are set, instead of the
    /// settings the hooks' metadata declares with none set.
    pub fn settings(mut self, settings: Settings) -> Self {
        self.settings = Some(settings);
        self
    }

    /// Creates the session's state and log, and links its hooks.
    pub fn build(self) -> Result<Session, EngineError> {
        let settings = match self.settings {
            Some(settings) => settings,
            None => Settings::build(
                self.manifest,
                |hook| self.prepared.metadata(hook),
                &aw_data::Reserved {
                    flags: Vec::new(),
                    commands: Builtin::ALL.iter().map(|builtin| builtin.name().to_string()).collect(),
                },
            )
            .map_err(|error| EngineError::Settings(Box::new(error)))?,
        };
        let mut manifest = self.manifest.clone();
        manifest.apply_settings(&settings);
        let manifest = &manifest;
        let registry = Registry::new(
            settings,
            manifest
                .hooks()
                .iter()
                .filter(|hook| self.prepared.exports_commands(&hook.name))
                .map(|hook| hook.name.clone())
                .collect(),
            manifest
                .hooks()
                .iter()
                .filter(|hook| hook.joins(HookKind::Model))
                .map(|hook| hook.name.clone())
                .collect(),
            manifest
                .stack(HookKind::Input, &StackName::main())
                .flat_map(|hook| {
                    self.prepared
                        .metadata(&hook.name)
                        .map(|metadata| metadata.commands.clone())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|decl| (hook.name.clone(), decl))
                })
                .collect(),
        );
        let id = uuid::Uuid::now_v7().to_string();
        let paths = manifest.paths();
        let log = manifest.log();
        let session_dir = paths.session_dir(&id);
        let (sender, events) = mpsc::unbounded_channel();
        let (abort_sender, aborts) = mpsc::unbounded_channel();
        let lock = session::SessionLock::acquire(&session_dir)?;
        let services = Arc::new(Services {
            _lock: lock,
            state: StateStore::new(session_dir.clone()),
            conversation: ConversationStore::new(&session_dir, self.conversation)?,
            status: StatusBoard::new(manifest),
            log: LogSink::new(
                paths.log_file(manifest.label(), &id),
                id.clone(),
                log.level,
                log.stderr,
                sender.clone(),
            ),
            terminal: self.terminal,
            events: sender,
            aborts: abort_sender,
            registry,
        });
        let graph = Graph::link(
            self.runtime.engine(),
            manifest,
            self.prepared,
            self.env,
            &services,
            &self.ends,
        )?;
        services.registry.attach(graph.handles().clone());
        Ok(Session {
            id,
            driver: manifest.driver().map(HookRef::of),
            graph,
            services,
            events,
            aborts,
            session_dir,
        })
    }
}

/// A hook's error as a sentence fragment.
pub(crate) fn describe(error: &HookError) -> String {
    match error {
        HookError::Unsupported => "it does not support this call".to_string(),
        HookError::InvalidInput(message) => format!("invalid input: {message}"),
        HookError::Backend(message)
        | HookError::Denied(message)
        | HookError::Failed(message)
        | HookError::Unavailable(message) => message.clone(),
    }
}

impl SessionOutcome {
    /// The value of `hook`'s state `key`, if set.
    pub fn state(&self, hook: &str, key: &str) -> Option<Vec<u8>> {
        std::fs::read(session::state_file(
            &session::hook_state_dir(&self.session_dir, hook),
            key,
        ))
        .ok()
    }

    /// The conversation as the session left it; empty if nothing was said.
    pub fn conversation(&self) -> Result<Vec<session::Message>, session::ConversationError> {
        session::ConversationLog::read(&self.session_dir)
    }
}
