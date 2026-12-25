//! `aw run`: run an agent.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use aw_data::session::same_path;
use aw_data::{Defaults, Lockfile, ProcessEnv, ProgramStatusMode, ResolvedManifest};
use aw_engine::{
    Boundary, EngineError, LockPolicy, ManifestAnswer, ManifestRefusal, ManifestRequest, Reconfigured, ReloadAnswer,
    ReloadTrigger, Runtime, Session, SessionEvent, SessionFrontend, Terminal, TurnBoundary,
};
use futures::future::{Either, LocalBoxFuture};

use crate::chat::{
    ChatTerminal, ChatTurns, Console, ConsoleSettings, HISTORY_SIZE, HangUps, Interrupts, SlashCommands,
};
use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Notice, Status, StatusKind, count};
use crate::prepare::prepare;
use crate::reload::{ReloadApproval, Reloader, check_watchable, watch};
use crate::settings::settings_of;
use crate::target::ManifestTarget;
use crate::terminal_state::{SessionEnd, SharedStates, TerminalSignal, TerminalStates};
use crate::trust::{ApprovedAs, LoadedPlugins, TrustFrontend};
use crate::usage::UsageError;

/// What `aw run` shows while an agent runs, and how it asks the user to
/// approve a reload that widens what the agent can do.
pub trait RunFrontend: Frontend + ReloadApproval + TrustFrontend {
    /// The user's console, its line editor set up as `settings` say.
    fn console(&mut self, settings: ConsoleSettings) -> Arc<dyn Console>;

    /// Whether stdin is a terminal a person types at, so a run can be a
    /// chat: what the console's [`ConsoleInfo::input_terminal`] will say,
    /// asked before anything of the manifest runs. By default nobody is.
    ///
    /// [`ConsoleInfo::input_terminal`]: crate::ConsoleInfo::input_terminal
    fn input_terminal(&self) -> bool {
        false
    }

    /// Tells the terminal the session's state changed, as `signal` says.
    /// Called only when the terminal is to be told; a frontend without a
    /// terminal ignores it.
    fn terminal_state(&mut self, signal: &TerminalSignal) {
        let _ = signal;
    }

    /// From now on the run is in stdio mode: aw's own diagnostics go to
    /// stderr as JSON lines ([`notice_line`](crate::notice_line),
    /// [`status_line`](crate::status_line), [`error_line`](crate::error_line)),
    /// never as prose, and nothing is drawn.
    fn stdio_mode(&mut self) {}
}

/// `aw run`, ready to run.
#[derive(Debug)]
pub struct RunCommand {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    manifest: ResolvedManifest,
    prompt: Option<String>,
    /// The message the chat starts with.
    message: Option<String>,
    flags: BTreeMap<String, String>,
    interrupts: Interrupts,
    suggestion: Option<String>,
    /// Stdio mode (`aw -s`).
    stdio: bool,
    /// The id of the session it carries on, instead of starting one.
    resume: Option<String>,
    /// What `AW_PROGRAM_STATUS` says, if it is set.
    program_status: Option<ProgramStatusMode>,
    /// Whether manifest edits go to a fork of the manifest.
    fork: bool,
}

/// Builds a [`RunCommand`].
#[derive(Debug, Clone)]
pub struct RunCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    prompt: Option<String>,
    /// The message the chat starts with.
    message: Option<String>,
    flags: BTreeMap<String, String>,
    interrupts: Interrupts,
    suggestion: Option<String>,
    stdio: bool,
    resume: Option<String>,
    fork: bool,
}

/// How a run that completed ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    /// The session's id.
    pub session_id: String,
    /// The fork the session made of its manifest, by name.
    pub fork: Option<String>,
}

impl RunCommand {
    /// The environment it runs in and the manifest it uses.
    pub(crate) fn manifest_in(&self) -> (&ProcessEnv, &std::path::Path) {
        (&self.env, self.manifest.manifest_path())
    }

    /// Starts building `aw run` in `env`.
    pub fn builder(env: ProcessEnv) -> RunCommandBuilder {
        RunCommandBuilder {
            defaults: Defaults::builtin(&env),
            env,
            target: ManifestTarget::default(),
            prompt: None,
            message: None,
            flags: BTreeMap::new(),
            interrupts: Interrupts::default(),
            suggestion: None,
            stdio: false,
            resume: None,
            fork: false,
        }
    }

    /// The manifest it runs.
    pub fn manifest(&self) -> &ResolvedManifest {
        &self.manifest
    }

    /// Loads the components, pins new ones in the lock file and runs the
    /// driver to completion.
    pub async fn run_with_frontend(mut self, frontend: &mut dyn RunFrontend) -> Result<RunOutcome, AwError> {
        if self.stdio {
            frontend.stdio_mode();
        }
        // Without a chat nothing would read the message: say so rather
        // than lose it.
        if self.message.is_some() && !frontend.input_terminal() {
            return Err(UsageError::MessageWithoutTerminal.into());
        }
        // Before anything of a manifest the user did not choose is
        // fetched, compiled, written or run. In stdio mode stdin is a
        // protocol, never a person.
        crate::trust::ensure(
            &self.env,
            &self.target,
            &self.defaults,
            &self.manifest,
            !self.stdio,
            frontend,
        )
        .await?;
        let runtime = Runtime::new()?;
        let lock_path = self.manifest.lock_path();
        let mut lock = Lockfile::load(&lock_path)?;
        let pinned = lock.pins().len();
        let prepared = prepare(
            &runtime,
            &mut self.manifest,
            &self.env,
            &mut lock,
            LockPolicy::Verify,
            frontend,
        )
        .await?;
        for warning in self.manifest.warnings() {
            frontend.notice(Notice::Warning(crate::error::warning_text(warning)));
        }
        if prepared.lock_changed() {
            lock.save(&lock_path, self.manifest.links())?;
            if pinned == 0 {
                frontend.status(Status {
                    kind: StatusKind::Done,
                    subject: Some(display_path(&lock_path, &self.env)),
                    text: format!("pinned {}", count(lock.pins().len(), "component")),
                    detail: None,
                });
            }
        }
        let history = self.manifest.history_file();
        if let Some(dir) = history.parent()
            && let Err(error) = aw_data::create_owner_dir(dir)
        {
            frontend.notice(Notice::Warning(format!(
                "could not create {}, so this chat's lines are not kept: {error}",
                display_path(dir, &self.env)
            )));
        }
        let console = frontend.console(ConsoleSettings {
            history,
            history_size: HISTORY_SIZE,
            commands: SlashCommands::of(&self.manifest, &prepared),
            stdio: self.stdio,
        });
        self.manifest.pin(&lock);
        // With the lock aw just wrote and the kinds its hooks have.
        crate::trust::remember(&self.env, &self.manifest);
        let settings = settings_of(&self.manifest, &prepared, &self.flags)?;
        let chat = !self.stdio && self.prompt.is_none() && console.info().input_terminal;
        // A question is drawn on stderr: with that sent elsewhere nobody
        // sees it, so a stray key must not answer it.
        let can_approve = chat && console.info().status.terminal;
        let states = TerminalStates::new(
            self.manifest.terminal(),
            self.program_status,
            &self.env,
            chat,
            console.info().status.terminal,
            self.manifest.label(),
        );
        let hang_ups = self.interrupts.hang_ups();
        let terminal = if self.stdio {
            ChatTerminal::stdio(console, self.interrupts)
        } else {
            ChatTerminal::new(console, self.interrupts, self.prompt)
        };
        if let Some(text) = self.suggestion {
            // Shown only in a chat; the terminal drops it otherwise.
            terminal.suggest(text);
        }
        if let Some(message) = self.message {
            terminal.start_with(message);
        }
        let turns = terminal.turns();
        let approved_as = ApprovedAs::of(&self.manifest);
        let plugins = LoadedPlugins::of(&self.manifest);
        let mut session = Session::builder(&runtime, &self.manifest, &prepared, &self.env)
            .settings(settings)
            .terminal(Arc::new(terminal))
            .guard(crate::trust::guard(&self.env, &self.manifest, &approved_as, &plugins));
        if let Some(id) = &self.resume {
            session = session.resume(id);
        }
        let session = session.build()?;
        if let Some(resumed) = session.resumed() {
            crate::resume::announce(session.id(), resumed, &self.manifest, &self.env, frontend);
        }
        let boundary = session.reloads();
        if let Err(error) = check_watchable(self.manifest.manifest_path()) {
            frontend.notice(Notice::Warning(format!(
                "{error}: {} ({})",
                error.help().unwrap_or_default(),
                error.code()
            )));
        }
        let reloader = Reloader::builder(&runtime, self.env.clone(), self.target, self.manifest.clone())
            .defaults(self.defaults)
            .flags(self.flags)
            .chat(can_approve)
            .fork(self.fork)
            .approved_as(approved_as)
            .plugins(plugins)
            .boundary(Arc::clone(&boundary))
            .reporting(Rc::clone(&states), turns.clone())
            .build();
        let watcher = watch(
            Arc::clone(&reloader.watched),
            Arc::clone(&boundary),
            Arc::clone(&reloader.writes),
        );
        let mut events = Events {
            frontend,
            turns,
            states,
            reloader,
        };
        let triggers = futures::future::join(watcher, signals(hang_ups, boundary));
        let run = session.run_with_frontend(&mut events);
        let outcome = match futures::future::select(std::pin::pin!(run), std::pin::pin!(triggers)).await {
            Either::Left((outcome, _)) => outcome,
            Either::Right((_, run)) => run.await,
        };
        let outcome = outcome.map_err(AwError::from);
        events
            .states
            .borrow_mut()
            .done(SessionEnd::of(&outcome), &mut *events.frontend);
        let outcome = outcome?;
        let fork = events.reloader.forked_as().map(str::to_string);
        let frontend = events.frontend;
        frontend.status(Status {
            kind: StatusKind::Info,
            subject: None,
            text: "session".to_string(),
            detail: Some(if self.resume.is_some() {
                format!("{} (resumed)", outcome.id)
            } else {
                outcome.id.clone()
            }),
        });
        if let Some(fork) = &fork {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: "fork".to_string(),
                detail: Some(fork.clone()),
            });
        }
        Ok(RunOutcome {
            session_id: outcome.id,
            fork,
        })
    }
}

impl RunCommandBuilder {
    /// Runs the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Runs the manifest setup saved at `path`, with the directories given
    /// with `--add-dir`.
    pub(crate) fn set_up_at(mut self, path: std::path::PathBuf) -> Self {
        self.target = ManifestTarget {
            path: Some(path),
            add_dirs: self.target.add_dirs,
            ..ManifestTarget::default()
        };
        self
    }

    /// Runs `prompt` to completion instead of chatting.
    pub fn prompt(mut self, prompt: Option<String>) -> Self {
        self.prompt = prompt;
        self
    }

    /// Starts the chat with `message`, read as if the user had typed it,
    /// and keeps chatting.
    pub fn message(mut self, message: Option<String>) -> Self {
        self.message = message;
        self
    }

    /// Sets the hooks' settings with `flags`: values by flag name, as
    /// typed. Each is checked against its setting once the components are
    /// loaded.
    pub fn flags(mut self, flags: BTreeMap<String, String>) -> Self {
        self.flags = flags;
        self
    }

    /// Takes Ctrl-C presses from `interrupts`.
    pub fn interrupts(mut self, interrupts: Interrupts) -> Self {
        self.interrupts = interrupts;
        self
    }

    /// Suggests `suggestion` as the chat's first message, as a hook granted
    /// `suggest` can; nothing without a chat.
    pub fn suggestion(mut self, suggestion: Option<String>) -> Self {
        self.suggestion = suggestion;
        self
    }

    /// The first message it suggests, if any.
    pub fn suggested(&self) -> Option<&str> {
        self.suggestion.as_deref()
    }

    /// Uses `defaults` instead of the release's default hooks.
    pub fn defaults(mut self, defaults: Defaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// Runs in stdio mode (`aw -s`): until stdin ends, with stdin and
    /// stdout the line protocol of the hook granted `stdio`.
    pub fn stdio(mut self, stdio: bool) -> Self {
        self.stdio = stdio;
        self
    }

    /// Carries on the session `resume` names, an id, the start of one or
    /// `last`, instead of starting one. Its manifest is the one it runs.
    pub fn resume(mut self, resume: Option<String>) -> Self {
        self.resume = resume;
        self
    }

    /// Writes the manifest edits the agent makes to a new named manifest,
    /// a fork, instead of the one it runs (`--fork`). `AW_FORK` turns it
    /// on too.
    pub fn fork(mut self, fork: bool) -> Self {
        self.fork = fork;
        self
    }

    /// Checks the prompt, the message, `AW_PROGRAM_STATUS` and `AW_FORK`, finds the session to resume, if
    /// any, then finds and resolves the manifest. `--add-dir` with a manifest in
    /// which no hook takes the directories is an error.
    pub fn build(mut self) -> Result<RunCommand, AwError> {
        if self.stdio && self.prompt.is_some() {
            return Err(UsageError::Conflicts {
                a: "-s/--stdio".to_string(),
                b: "-p/--prompt".to_string(),
            }
            .into());
        }
        if self.prompt.as_ref().is_some_and(|prompt| prompt.trim().is_empty()) {
            return Err(UsageError::EmptyPrompt.into());
        }
        let program_status = ProgramStatusMode::from_env(&self.env)?;
        let fork = self.fork || crate::fork::from_env(&self.env)?;
        if let Some(message) = &self.message {
            let other = match (&self.prompt, self.stdio) {
                (Some(_), _) => Some("-p/--prompt"),
                (None, true) => Some("-s/--stdio"),
                (None, false) => None,
            };
            if let Some(other) = other {
                return Err(UsageError::Conflicts {
                    a: "--message".to_string(),
                    b: other.to_string(),
                }
                .into());
            }
            if message.trim().is_empty() {
                return Err(UsageError::EmptyMessage.into());
            }
        }
        let mut resume = None;
        if let Some(wanted) = &self.resume {
            let (session, target) = crate::resume::find(wanted, &self.target, &self.env, &self.defaults)?;
            self.target = target;
            resume = Some(session);
        }
        let mut manifest = self.target.resolve_with(&self.env, self.defaults.clone())?;
        if let Some(session) = &resume
            && !same_path(manifest.paths().state_dir(), &session.state_dir)
        {
            // The manifest keeps its state elsewhere now; the session stays
            // where it is.
            self.target.overrides.state_dir = Some(session.state_dir.clone());
            manifest = self.target.resolve_with(&self.env, self.defaults.clone())?;
        }
        // The directories would reach nobody: say so rather than send the
        // agent to places it cannot open.
        if !self.target.add_dirs.is_empty() && !manifest.takes_added_dirs() {
            return Err(AwError::AddDirNotTaken {
                path: manifest.manifest_path().to_path_buf(),
            });
        }
        Ok(RunCommand {
            env: self.env,
            target: self.target,
            defaults: self.defaults,
            manifest,
            prompt: self.prompt,
            message: self.message,
            flags: self.flags,
            interrupts: self.interrupts,
            suggestion: self.suggestion,
            stdio: self.stdio,
            resume: resume.map(|session| session.id),
            program_status,
            fork,
        })
    }
}

/// Queues a reload each time the process is told to (`SIGHUP`).
async fn signals(mut hang_ups: HangUps, boundary: Arc<TurnBoundary>) {
    while hang_ups.next().await {
        boundary.reload(ReloadTrigger::Signal);
    }
}

/// Turns session events into notices, and carries out reloads.
struct Events<'a, 'r> {
    frontend: &'a mut dyn RunFrontend,
    reloader: Reloader<'r>,
    states: SharedStates,
    /// The chat, told of the session's activity.
    turns: ChatTurns,
}

impl SessionFrontend for Events<'_, '_> {
    fn reload(&mut self, trigger: ReloadTrigger, boundary: Boundary) -> LocalBoxFuture<'_, ReloadAnswer> {
        let Events { frontend, reloader, .. } = self;
        Box::pin(reloader.reload(trigger, boundary, &mut **frontend))
    }

    fn reloaded(&mut self, result: Result<Reconfigured, EngineError>) {
        self.reloader.reloaded(result, &mut *self.frontend);
    }

    fn manifest(&mut self, request: ManifestRequest) -> LocalBoxFuture<'_, Result<ManifestAnswer, ManifestRefusal>> {
        let Events { frontend, reloader, .. } = self;
        Box::pin(reloader.manifest(request, &mut **frontend))
    }

    fn event(&mut self, event: SessionEvent) {
        let notice = match event {
            SessionEvent::Log(record) => Notice::Log {
                level: record.level,
                source: record.hook,
                message: record.message,
            },
            SessionEvent::Denied(denial) => Notice::Error(AwError::Denied(denial)),
            SessionEvent::HookFailed(failure) => Notice::Error(AwError::Engine(EngineError::HookFailed(failure))),
            SessionEvent::Rejected(rejection) => Notice::Error(AwError::Rejected(rejection)),
            SessionEvent::Activity(activity) => {
                if !self.turns.on(activity) {
                    return;
                }
                return self
                    .states
                    .borrow_mut()
                    .on(activity, self.turns.interrupted(), &mut *self.frontend);
            }
        };
        self.frontend.notice(notice);
    }
}
