//! A session: the linked hooks of one manifest, run by its driver.

use std::path::PathBuf;
use std::sync::Arc;

use aw_data::{ProcessEnv, ResolvedManifest};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::bindings::types::HookError;
use crate::component_store::Prepared;
use crate::ends::{StackEnds, TerminalDefaults};
use crate::error::{Denial, EngineError, HookFailure, HookRef};
use crate::graph::Graph;
use crate::host::{LogRecord, LogSink, NoTerminal, StateStore, Terminal};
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
    state_dir: PathBuf,
}

/// How a session that ran to completion ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOutcome {
    /// The session's id.
    pub id: String,
    /// Where its `aw:host/state` values are.
    pub state_dir: PathBuf,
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
        }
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
        LiveHooks::new(handles, tasks, self.events, self.aborts, self.state_dir)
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
            state_dir,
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
        while let Ok(event) = events.try_recv() {
            dispatch(frontend, &driver, event);
        }
        match result? {
            Ok(Ok(())) => Ok(SessionOutcome {
                id,
                state_dir,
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

    /// Creates the session's state and log, and links its hooks.
    pub fn build(self) -> Result<Session, EngineError> {
        let id = uuid::Uuid::now_v7().to_string();
        let paths = self.manifest.paths();
        let log = self.manifest.log();
        let state_dir = paths.session_dir(&id).join("state");
        let (sender, events) = mpsc::unbounded_channel();
        let (abort_sender, aborts) = mpsc::unbounded_channel();
        let services = Arc::new(Services {
            state: StateStore::new(state_dir.clone()),
            log: LogSink::new(
                paths.log_file(self.manifest.label(), &id),
                id.clone(),
                log.level,
                log.stderr,
                sender.clone(),
            ),
            terminal: self.terminal,
            events: sender,
            aborts: abort_sender,
        });
        let graph = Graph::link(
            self.runtime.engine(),
            self.manifest,
            self.prepared,
            self.env,
            &services,
            &self.ends,
        )?;
        Ok(Session {
            id,
            driver: self.manifest.driver().map(HookRef::of),
            graph,
            services,
            events,
            aborts,
            state_dir,
        })
    }
}

/// The driver's error as a sentence fragment.
fn describe(error: &HookError) -> String {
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
    /// The value of `key` in the session's state, if set.
    pub fn state(&self, key: &str) -> Option<Vec<u8>> {
        std::fs::read(self.state_dir.join(key)).ok()
    }
}
