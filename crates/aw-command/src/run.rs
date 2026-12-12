//! `aw run`: run an agent.

use std::collections::BTreeMap;
use std::sync::Arc;

use aw_data::{Defaults, Lockfile, ProcessEnv, ResolvedManifest};
use aw_engine::{EngineError, LockPolicy, Runtime, Session, SessionEvent, SessionFrontend};

use crate::chat::{ChatTerminal, Console, ConsoleSettings, HISTORY_SIZE, Interrupts, SlashCommands};
use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Notice, Status, StatusKind, count};
use crate::prepare::prepare;
use crate::settings::settings_of;
use crate::target::ManifestTarget;
use crate::usage::UsageError;

/// What `aw run` shows while an agent runs.
pub trait RunFrontend: Frontend {
    /// The user's console, its line editor set up as `settings` say.
    fn console(&mut self, settings: ConsoleSettings) -> Arc<dyn Console>;
}

/// `aw run`, ready to run.
#[derive(Debug)]
pub struct RunCommand {
    env: ProcessEnv,
    manifest: ResolvedManifest,
    prompt: Option<String>,
    flags: BTreeMap<String, String>,
    interrupts: Interrupts,
}

/// Builds a [`RunCommand`].
#[derive(Debug, Clone)]
pub struct RunCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    prompt: Option<String>,
    flags: BTreeMap<String, String>,
    interrupts: Interrupts,
}

/// How a run that completed ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    /// The session's id.
    pub session_id: String,
}

impl RunCommand {
    /// Starts building `aw run` in `env`.
    pub fn builder(env: ProcessEnv) -> RunCommandBuilder {
        RunCommandBuilder {
            defaults: Defaults::builtin(&env),
            env,
            target: ManifestTarget::default(),
            prompt: None,
            flags: BTreeMap::new(),
            interrupts: Interrupts::default(),
        }
    }

    /// The manifest it runs.
    pub fn manifest(&self) -> &ResolvedManifest {
        &self.manifest
    }

    /// Loads the components, pins new ones in the lock file and runs the
    /// driver to completion.
    pub async fn run_with_frontend(mut self, frontend: &mut dyn RunFrontend) -> Result<RunOutcome, AwError> {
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
        if prepared.lock_changed() {
            lock.save(&lock_path)?;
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
            && let Err(error) = std::fs::create_dir_all(dir)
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
        });
        let settings = settings_of(&self.manifest, &prepared, &self.flags)?;
        let terminal = ChatTerminal::new(console, self.interrupts, self.prompt);
        let session = Session::builder(&runtime, &self.manifest, &prepared, &self.env)
            .settings(settings)
            .terminal(Arc::new(terminal))
            .build()?;
        let outcome = session.run_with_frontend(&mut Events(frontend)).await?;
        frontend.status(Status {
            kind: StatusKind::Info,
            subject: None,
            text: "session".to_string(),
            detail: Some(outcome.id.clone()),
        });
        Ok(RunOutcome { session_id: outcome.id })
    }
}

impl RunCommandBuilder {
    /// Runs the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Runs `prompt` to completion instead of chatting.
    pub fn prompt(mut self, prompt: Option<String>) -> Self {
        self.prompt = prompt;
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

    /// Uses `defaults` instead of the release's default hooks.
    pub fn defaults(mut self, defaults: Defaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// Checks the prompt, then finds and resolves the manifest.
    pub fn build(self) -> Result<RunCommand, AwError> {
        if self.prompt.as_ref().is_some_and(|prompt| prompt.trim().is_empty()) {
            return Err(UsageError::EmptyPrompt.into());
        }
        let manifest = self.target.resolve_with(&self.env, self.defaults)?;
        Ok(RunCommand {
            env: self.env,
            manifest,
            prompt: self.prompt,
            flags: self.flags,
            interrupts: self.interrupts,
        })
    }
}

/// Turns session events into notices.
struct Events<'a>(&'a mut dyn RunFrontend);

impl SessionFrontend for Events<'_> {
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
        };
        self.0.notice(notice);
    }
}
