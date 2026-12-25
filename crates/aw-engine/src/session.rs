//! A session: the linked hooks of one manifest, run by its driver.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use aw_data::{HookKind, ProcessEnv, ResolvedManifest, SettingError, Settings, StackName, session};
use futures::future::LocalBoxFuture;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::bindings::turn::StepOutcome;
use crate::bindings::types::{HookError, Message};
use crate::commands::{Boundary, Builtin, CommandHooks, Registry, ReloadRequest, ReloadTrigger, TurnBoundary};
use crate::component_store::Prepared;
use crate::ends::{StackEnds, TerminalDefaults};
use crate::error::{Denial, EngineError, FailureReason, HookFailure, HookRef};
use crate::graph::{Graph, Reconfigured};
use crate::host::{ConversationStore, LogRecord, LogSink, NoTerminal, StateStore, StatusBoard, Terminal};
use crate::live::{LiveHook, LiveHooks};
use crate::manifest::{ManifestAnswer, ManifestMessage, ManifestRefusal, ManifestRequest};
use crate::runtime::Runtime;
use crate::sandbox::{InstanceGuard, Services};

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
    /// What the session is doing changed, for a frontend that reports it
    /// to the terminal.
    Activity(Activity),
}

/// What the session is doing, as the host sees it: the driver's calls to
/// the output stack and hooks' reads of the terminal. Hooks cannot report
/// it themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// The driver started a turn (`turn-start`).
    TurnStarted,
    /// The driver ended a turn (`turn-end`).
    TurnEnded,
    /// The turn failed: the driver reported the failure that ended it
    /// (`error`), its completion failed, or the model cut its answer short.
    TurnFailed,
    /// A hook waits for the user's next line.
    Reading,
    /// A hook waits for the user to press a key: a question, an approval
    /// or a picker, for this reason.
    Asking(AskReason),
    /// The key was pressed, or reading it failed.
    Answered,
}

/// Why the user is asked something. The host decides it from who asks
/// (`security.md` rule 9), so no hook can choose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskReason {
    /// A gate asks the user through the prompt stack, about a call it
    /// judges.
    Permission,
    /// Anything else: a question of another hook, a picker, or aw's own.
    Question,
}

/// Why a slash command, or the change it asked for, did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Shows what happens in a session, and supplies the manifest it reloads
/// to.
pub trait SessionFrontend {
    /// Called for each event, in order, while the session runs.
    fn event(&mut self, event: SessionEvent);

    /// A reload was asked for (`trigger`) and the session reached
    /// `boundary`: the manifest to run from now on, or that the session
    /// keeps running as it is. Nothing else happens in the session until it
    /// answers, so it may ask the user.
    ///
    /// At [`Boundary::Step`] the driver is mid-turn, so the answer is
    /// [`ReloadAnswer::Apply`] only for a manifest that changes nothing but
    /// model, context, tools and gate hooks; any other change is
    /// [`ReloadAnswer::Deferred`], and is offered again at the turn
    /// boundary. By default, reloads are ignored.
    fn reload(&mut self, trigger: ReloadTrigger, boundary: Boundary) -> LocalBoxFuture<'_, ReloadAnswer> {
        let _ = (trigger, boundary);
        Box::pin(async { ReloadAnswer::Unchanged })
    }

    /// What came of the reload [`reload`](Self::reload) returned: what it
    /// did to the hooks, or why the session runs on unchanged.
    fn reloaded(&mut self, result: Result<Reconfigured, EngineError>) {
        let _ = result;
    }

    /// A hook granted `manifest` called `aw:host/manifest`: the answer, or
    /// why nothing changed. Nothing else happens in the session until it
    /// answers, so it may ask the user. By default, the manifest cannot be
    /// read or changed.
    fn manifest(&mut self, request: ManifestRequest) -> LocalBoxFuture<'_, Result<ManifestAnswer, ManifestRefusal>> {
        let _ = request;
        Box::pin(async {
            Err(ManifestRefusal::Failed(
                "this session cannot read or change its manifest".to_string(),
            ))
        })
    }
}

/// Ignores every event.
impl SessionFrontend for () {
    fn event(&mut self, _event: SessionEvent) {}
}

/// What a frontend answers a reload that reached a boundary.
pub enum ReloadAnswer {
    /// Swap to this manifest now.
    Apply(Box<Reload>),
    /// Run on as it is: nothing changed, or the reload was declined,
    /// refused or failed. The reload is no longer queued.
    Unchanged,
    /// The change may not apply at this boundary. It stays queued for the
    /// turn boundary. Only an answer at [`Boundary::Step`].
    Deferred,
}

/// A manifest to reload a running session to.
pub struct Reload {
    /// The manifest, resolved, its kinds bound.
    pub manifest: ResolvedManifest,
    /// Its components.
    pub prepared: Prepared,
    /// Its settings, flags applied. Run-time values of hooks still there
    /// carry over.
    pub settings: Settings,
}

/// A session, linked and ready to run.
pub struct Session {
    id: String,
    driver: Option<HookRef>,
    core: Core,
    receivers: Receivers,
    session_dir: PathBuf,
    resumed: Option<Resumed>,
}

/// What a session that was resumed carries on with, and what changed since
/// it last ran.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Resumed {
    /// How many messages its conversation holds.
    pub messages: usize,
    /// Whether its driver is not the one it last ran with: another hook, or
    /// another build of its component.
    pub driver_changed: bool,
    /// The directory it last ran in, when it now runs in another.
    pub moved_from: Option<PathBuf>,
}

/// The hooks of a session and what they share.
struct Core {
    graph: Graph,
    services: Arc<Services>,
    tasks: JoinSet<()>,
}

impl Core {
    async fn reconfigure(
        &mut self,
        new: ResolvedManifest,
        prepared: &Prepared,
        mut settings: Settings,
    ) -> Result<Reconfigured, EngineError> {
        new.require_variables()
            .map_err(|error| EngineError::Manifest(Box::new(error)))?;
        let running = self.services.registry.active_settings();
        settings.keep_runtime(&running);
        let mut manifest = new;
        manifest.apply_settings(&settings);
        let reconfigured = self
            .graph
            .reconfigure(&manifest, prepared, &running, &mut self.tasks)
            .await?;
        self.services.registry.reconfigure(
            settings,
            command_hooks(&manifest, prepared),
            self.graph.handles().clone(),
        );
        let shown = self.services.status.lines();
        self.services.status.reconfigure(&manifest);
        self.services.terminal.live_order(live_order(&manifest));
        let lines = self.services.status.lines();
        if lines != shown {
            self.services.terminal.status(lines);
        }
        Ok(reconfigured)
    }
}

/// What the session's run loop listens to.
struct Receivers {
    events: crate::events::EventReceiver,
    aborts: mpsc::UnboundedReceiver<EngineError>,
    reloads: mpsc::UnboundedReceiver<ReloadRequest>,
    manifest: mpsc::UnboundedReceiver<ManifestMessage>,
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
    guard: Option<Arc<dyn InstanceGuard>>,
    resume: Option<String>,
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
            guard: None,
            resume: None,
        }
    }

    /// The session's settings, with every value set so far.
    pub fn settings(&self) -> Settings {
        self.core.services.registry.settings()
    }

    /// The session's id, a UUIDv7.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// What the session carries on with, when it was built with
    /// [`SessionBuilder::resume`].
    pub fn resumed(&self) -> Option<&Resumed> {
        self.resumed.as_ref()
    }

    /// Where reloads wait for the next boundary: a step boundary the
    /// driver offers, or the turn boundary. Ask for one with
    /// [`TurnBoundary::reload`]; the session asks its frontend for the
    /// manifest when a boundary comes.
    pub fn reloads(&self) -> Arc<TurnBoundary> {
        Arc::clone(&self.core.services.registry.boundary)
    }

    /// Replaces the session's hooks with those of `new`, whose components
    /// `prepared` holds, with `settings`: run-time values of hooks still
    /// there carry over, and `new` runs with the config they give.
    ///
    /// Hooks that are new, or whose component, config, grants, limits,
    /// kinds or plugin files change, get new instances, made before anything is swapped;
    /// the others keep theirs. Then the routes between hooks swap in one
    /// step, and instances of removed and replaced hooks stop. The
    /// conversation and every hook's state stay: they live in the host. If
    /// a new hook cannot be linked or started, or the driver would change,
    /// the session is left as it was and the error says why.
    ///
    /// A running session calls this at a turn or step boundary when its
    /// frontend answers [`SessionFrontend::reload`] with a manifest; call
    /// it directly only on a session that is not running.
    pub async fn reconfigure(
        &mut self,
        new: ResolvedManifest,
        prepared: &Prepared,
        settings: Settings,
    ) -> Result<Reconfigured, EngineError> {
        self.core.reconfigure(new, prepared, settings).await
    }

    /// Starts every hook without running the driver, so the caller can call
    /// hooks directly, as the hook test harness does.
    pub fn start(self) -> LiveHooks {
        let Session {
            mut core,
            receivers,
            session_dir,
            ..
        } = self;
        core.graph.spawn(&mut core.tasks);
        LiveHooks::new(
            core.graph.handles().clone(),
            core.tasks,
            receivers.events,
            receivers.aborts,
            session_dir,
            core.services,
        )
    }

    /// Runs the driver to completion, passing events to `frontend` as they
    /// happen, and reloading at turn and step boundaries as it answers.
    pub async fn run_with_frontend(self, frontend: &mut dyn SessionFrontend) -> Result<SessionOutcome, EngineError> {
        let Session {
            id,
            driver,
            mut core,
            receivers:
                Receivers {
                    mut events,
                    mut aborts,
                    mut reloads,
                    mut manifest,
                },
            session_dir,
            ..
        } = self;
        let driver = driver.ok_or(EngineError::NoDriver)?;
        // Also when the caller drops this future, as Ctrl-C does.
        let _processes = core.services.processes.end_on_drop();
        core.services.run();
        core.graph.spawn(&mut core.tasks);
        // Before the driver runs: a tool name two hooks offer is refused
        // rather than left to shadow one of them.
        if let Err(error) = core.graph.check_tools().await {
            let Core { graph, mut tasks, .. } = core;
            drop(graph);
            tasks.shutdown().await;
            return Err(error);
        }
        let handle = core
            .graph
            .handles()
            .get(&driver.name)
            .cloned()
            .map(LiveHook::new)
            .ok_or(EngineError::NoDriver)?;
        let run = handle.run();
        tokio::pin!(run);
        let result = loop {
            tokio::select! {
                biased;
                event = events.recv() => dispatch(frontend, &*core.services.terminal, &driver, event),
                Some(error) = aborts.recv() => break Err(error),
                Some(request) = reloads.recv() => {
                    while let Ok(event) = events.try_recv() {
                        dispatch(frontend, &*core.services.terminal, &driver, event);
                    }
                    let outcome = match frontend.reload(request.trigger, request.boundary).await {
                        ReloadAnswer::Apply(reload) => {
                            let reload = *reload;
                            let result = core.reconfigure(reload.manifest, &reload.prepared, reload.settings).await;
                            let outcome = match &result {
                                Ok(_) => StepOutcome::Reloaded,
                                Err(_) => StepOutcome::Unchanged,
                            };
                            frontend.reloaded(result);
                            outcome
                        }
                        ReloadAnswer::Unchanged => StepOutcome::Unchanged,
                        ReloadAnswer::Deferred => StepOutcome::Deferred,
                    };
                    request.finish(outcome);
                }
                Some(message) = manifest.recv() => {
                    while let Ok(event) = events.try_recv() {
                        dispatch(frontend, &*core.services.terminal, &driver, event);
                    }
                    let answer = frontend.manifest(message.request).await;
                    let _ = message.reply.send(answer);
                }
                result = &mut run => break Ok(result),
            }
        };
        let Core {
            graph,
            services,
            mut tasks,
        } = core;
        drop(graph);
        tasks.shutdown().await;
        if !services.status.lines().is_empty() {
            services.terminal.status(Vec::new());
        }
        while let Ok(event) = events.try_recv() {
            dispatch(frontend, &*services.terminal, &driver, event);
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

/// The hooks the registry routes commands to.
fn command_hooks(manifest: &ResolvedManifest, prepared: &Prepared) -> CommandHooks {
    CommandHooks {
        commands: manifest
            .hooks()
            .iter()
            .filter(|hook| prepared.exports_commands(&hook.name))
            .map(|hook| hook.name.clone())
            .collect(),
        models: manifest
            .hooks()
            .iter()
            .filter(|hook| hook.joins(HookKind::Model))
            .map(|hook| hook.name.clone())
            .collect(),
        input: manifest
            .stack(HookKind::Input, &StackName::main())
            .flat_map(|hook| {
                prepared
                    .metadata(&hook.name)
                    .map(|metadata| metadata.commands.clone())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|decl| (hook.name.clone(), decl))
            })
            .collect(),
    }
}

/// Passes `event` on, except the driver's own failure, which ends the session
/// as its error.
fn dispatch(frontend: &mut dyn SessionFrontend, terminal: &dyn Terminal, driver: &HookRef, event: SessionEvent) {
    if let SessionEvent::HookFailed(failure) = &event
        && failure.hook == *driver
    {
        return;
    }
    if let SessionEvent::Activity(activity @ (Activity::TurnStarted | Activity::TurnEnded)) = &event {
        terminal.turn_activity(*activity);
    }
    frontend.event(event);
}

fn live_order(manifest: &ResolvedManifest) -> Vec<String> {
    manifest
        .hooks()
        .iter()
        .filter(|hook| hook.grants.terminal)
        .map(|hook| hook.name.clone())
        .collect()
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

    /// Asks `guard` before an instance is made while the session runs.
    pub fn guard(mut self, guard: Arc<dyn InstanceGuard>) -> Self {
        self.guard = Some(guard);
        self
    }

    /// Carries on the session `id` instead of starting one: opens its
    /// directory, conversation and hooks' state as they are, under its
    /// lock. Building fails, and creates nothing, when there is no such
    /// session or it has no record; it fails without touching the session
    /// when another aw is using it.
    pub fn resume(mut self, id: impl Into<String>) -> Self {
        self.resume = Some(id.into());
        self
    }

    /// Creates the session's state and log, or opens those of the session
    /// it resumes, links its hooks and writes its record
    /// ([`session::SessionRecord`]). A manifest whose hooks read a variable
    /// that is not set is refused first, with nothing written.
    pub fn build(self) -> Result<Session, EngineError> {
        self.manifest
            .require_variables()
            .map_err(|error| EngineError::Manifest(Box::new(error)))?;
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
            command_hooks(manifest, self.prepared),
            manifest.driver().map(|driver| driver.name.clone()),
        );
        let paths = manifest.paths();
        let log = manifest.log();
        let id = match &self.resume {
            // Before the lock, which would create the directory.
            Some(id) if !paths.session_dir(id).join(session::RECORD_FILE).is_file() => {
                return Err(EngineError::NoSession { id: id.clone() });
            }
            Some(id) => id.clone(),
            None => uuid::Uuid::now_v7().to_string(),
        };
        let session_dir = paths.session_dir(&id);
        let (sender, events) = crate::events::channel();
        let (abort_sender, aborts) = mpsc::unbounded_channel();
        let (manifest_sender, manifest_calls) = mpsc::unbounded_channel();
        let lock = session::SessionLock::acquire(&session_dir)?;
        let last = match self.resume {
            Some(_) => session::SessionRecord::load(&session_dir)?,
            None => None,
        };
        let services = Arc::new(Services {
            _lock: lock,
            state: StateStore::new(session_dir.clone())?,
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
            manifest: manifest_sender,
            running: AtomicBool::new(false),
            processes: crate::host::Processes::default(),
            guard: self.guard,
        });
        let graph = Graph::link(
            self.runtime.engine(),
            manifest,
            self.prepared,
            self.env,
            &services,
            &self.ends,
        )?;
        services.terminal.live_order(live_order(manifest));
        services.registry.attach(graph.handles().clone());
        let (reload_sender, reloads) = mpsc::unbounded_channel();
        services.registry.boundary.serve_reloads(reload_sender);
        let record = record(&id, manifest, self.prepared, self.env, last.as_ref());
        if let Some(record) = &record
            && last.as_ref() != Some(record)
        {
            record.save(&session_dir).map_err(|source| EngineError::Write {
                path: session_dir.join(session::RECORD_FILE),
                source,
            })?;
        }
        let resumed = last.map(|last| Resumed {
            messages: services.conversation.length(),
            driver_changed: record.is_some_and(|record| record.driver != last.driver),
            moved_from: (!session::same_path(&last.cwd, self.env.cwd())).then_some(last.cwd),
        });
        Ok(Session {
            id,
            resumed,
            driver: manifest.driver().map(HookRef::of),
            core: Core {
                graph,
                services,
                tasks: JoinSet::new(),
            },
            receivers: Receivers {
                events,
                aborts,
                reloads,
                manifest: manifest_calls,
            },
            session_dir,
        })
    }
}

/// The record of session `id` as it runs now: what `last` says of when it
/// started and how its manifest was found stays. None without a driver, as
/// in a hook's tests: nothing would carry such a session on.
fn record(
    id: &str,
    manifest: &ResolvedManifest,
    prepared: &Prepared,
    env: &ProcessEnv,
    last: Option<&session::SessionRecord>,
) -> Option<session::SessionRecord> {
    let driver = manifest.driver()?;
    let cwd = match last {
        Some(last) if session::same_path(&last.cwd, env.cwd()) => last.cwd.clone(),
        _ => session::recorded_path(env.cwd()),
    };
    Some(session::SessionRecord {
        id: id.to_string(),
        created: last.map_or_else(
            || aw_data::rfc3339_millis(std::time::SystemTime::now()),
            |last| last.created.clone(),
        ),
        cwd,
        manifest: last.map_or_else(
            || session::RecordedManifest {
                path: session::recorded_path(manifest.manifest_path()),
                name: manifest.label().to_string(),
                chosen: !manifest.needs_approval(),
            },
            |last| last.manifest.clone(),
        ),
        driver: session::RecordedDriver {
            hook: driver.name.clone(),
            digest: prepared.digest(&driver.name)?.to_string(),
        },
    })
}

/// A hook's error as a sentence fragment. The message is the hook's own
/// text and is shown to the user, so it keeps no control characters or
/// escape sequences.
pub(crate) fn describe(error: &HookError) -> String {
    let plain = |message: &str| crate::host::text::sanitize(message, crate::host::text::Keep::Plain);
    match error {
        HookError::Unsupported => "it does not support this call".to_string(),
        HookError::InvalidInput(message) => format!("invalid input: {}", plain(message)),
        HookError::Backend(message)
        | HookError::Denied(message)
        | HookError::Failed(message)
        | HookError::Unavailable(message) => plain(message),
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
