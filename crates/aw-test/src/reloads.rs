//! A session frontend that edits and reloads the manifest, for tests of
//! when reloads apply: at the driver's step boundary or at the turn.
//!
//! `aw run` does this in `aw-command`, which `aw-test` may not use, so this
//! is the least of it: an edit through `aw:host/manifest` is written to the
//! file and queues a reload, as the watcher would; a reload resolves the
//! file again, prepares its components and classifies it against what runs
//! with `aw_data::manifest::classify`. At a step it applies only what
//! [`Classification::applies_mid_turn`] allows, deferring the rest to the
//! turn, as `wit.md` rule 10 says. Nobody is asked to approve anything.

use std::sync::Arc;

use aw_data::manifest::{Classification, classify, edit};
use aw_data::{AwHome, Defaults, Manifest, ProcessEnv, Reserved, ResolvedManifest, Settings, SourceFile};
use aw_engine::{
    AppliesAt, Boundary, Builtin, EditSummary, EngineError, ManifestAnswer, ManifestCall, ManifestRefusal,
    ManifestRequest, Reconfigured, Reload, ReloadAnswer, ReloadTrigger, Runtime, TurnBoundary,
};

use crate::ScriptedTerminal;
use crate::home::prepare;

/// A reload the session offered its frontend at a boundary, and what came
/// of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// Why the reload was asked for.
    pub trigger: ReloadTrigger,
    /// Where the session offered it: a step boundary or the turn.
    pub boundary: Boundary,
    /// What came of it.
    pub outcome: Offered,
}

/// What came of an [`Offer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offered {
    /// The session swapped to the new manifest.
    Applied,
    /// Nothing changed, so the session runs on as it is.
    Unchanged,
    /// The change may not apply at this step: it waits for the turn.
    Deferred,
    /// The user pressed Ctrl-C when asked
    /// ([`ScriptedTerminal::interrupt_at_reload`]): the session runs on as
    /// it is, and its turn is interrupted.
    Interrupted,
    /// The reload failed, with why.
    Failed(String),
}

/// Edits and reloads the manifest of a running session.
pub(crate) struct Editor {
    runtime: Runtime,
    env: ProcessEnv,
    defaults: Defaults,
    /// The manifest the session runs now, its kinds bound.
    running: ResolvedManifest,
    pending: Option<ResolvedManifest>,
    boundary: Arc<TurnBoundary>,
    /// Where the user presses Ctrl-C, if the session has a terminal.
    terminal: Option<Arc<ScriptedTerminal>>,
    pub(crate) offers: Vec<Offer>,
}

impl Editor {
    pub(crate) fn new(
        runtime: Runtime,
        env: ProcessEnv,
        defaults: Defaults,
        running: ResolvedManifest,
        boundary: Arc<TurnBoundary>,
        terminal: Option<Arc<ScriptedTerminal>>,
    ) -> Self {
        Self {
            runtime,
            env,
            defaults,
            running,
            pending: None,
            boundary,
            terminal,
            offers: Vec::new(),
        }
    }

    /// The manifest file, resolved again.
    fn resolve(&self) -> Result<ResolvedManifest, String> {
        let home = AwHome::resolve(&self.env).map_err(|error| error.to_string())?;
        let manifest = Manifest::load(self.running.manifest_path()).map_err(|error| error.to_string())?;
        ResolvedManifest::builder(manifest, &self.env, &home)
            .defaults(self.defaults.clone())
            .build()
            .map_err(|error| error.to_string())
    }

    /// Answers a hook's call to `aw:host/manifest`.
    pub(crate) fn manifest(&mut self, request: ManifestRequest) -> Result<ManifestAnswer, ManifestRefusal> {
        let path = self.running.manifest_path().to_path_buf();
        let text = std::fs::read_to_string(&path).map_err(|error| ManifestRefusal::Failed(error.to_string()))?;
        let edits = match request.call {
            ManifestCall::Current => return Ok(ManifestAnswer::Current(text)),
            ManifestCall::Apply(edits) => edits,
            other => {
                return Err(ManifestRefusal::Failed(format!(
                    "the test frontend does not answer `{}`",
                    other.name()
                )));
            }
        };
        let edited = edit(&SourceFile::new(&path, text), &edits, &[])
            .map_err(|error| ManifestRefusal::Invalid(error.to_string()))?;
        std::fs::write(&path, edited.text).map_err(|error| ManifestRefusal::Failed(error.to_string()))?;
        let new = self.resolve().map_err(ManifestRefusal::Invalid)?;
        let classification = classify(&self.running, &new);
        // Every write queues a reload, as the watcher would.
        self.boundary.reload(ReloadTrigger::Manifest);
        Ok(ManifestAnswer::Summary(EditSummary {
            class: classification.class,
            applies: applies(&classification),
            diff: classification.diff.clone(),
            changes: classification.changes.iter().map(ToString::to_string).collect(),
        }))
    }

    /// Answers a reload offered at `boundary`.
    pub(crate) async fn reload(&mut self, trigger: ReloadTrigger, boundary: Boundary) -> ReloadAnswer {
        let stopped = self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.interrupted_at_reload());
        let (outcome, answer) = if stopped {
            (Offered::Interrupted, ReloadAnswer::Unchanged)
        } else {
            self.answer(boundary).await
        };
        self.offers.push(Offer {
            trigger,
            boundary,
            outcome,
        });
        answer
    }

    async fn answer(&mut self, boundary: Boundary) -> (Offered, ReloadAnswer) {
        let mut new = match self.resolve() {
            Ok(new) => new,
            Err(error) => return (Offered::Failed(error), ReloadAnswer::Unchanged),
        };
        let prepared = match prepare(&self.runtime, &mut new).await {
            Ok(prepared) => prepared,
            Err(error) => return (Offered::Failed(error.to_string()), ReloadAnswer::Unchanged),
        };
        let classification = classify(&self.running, &new);
        if classification.hooks.is_empty() && classification.changes.is_empty() && !classification.aw_changed {
            return (Offered::Unchanged, ReloadAnswer::Unchanged);
        }
        if !classification.restart.is_empty() {
            return (
                Offered::Failed(format!("needs a restart: {}", classification.restart.join("; "))),
                ReloadAnswer::Unchanged,
            );
        }
        if boundary == Boundary::Step && !classification.applies_mid_turn() {
            return (Offered::Deferred, ReloadAnswer::Deferred);
        }
        let settings = match Settings::build(&new, |hook| prepared.metadata(hook), &reserved()) {
            Ok(settings) => settings,
            Err(error) => return (Offered::Failed(error.to_string()), ReloadAnswer::Unchanged),
        };
        self.pending = Some(new.clone());
        // Applied, unless the session's reconfigure fails: see `reloaded`.
        (
            Offered::Applied,
            ReloadAnswer::Apply(Box::new(Reload {
                manifest: new,
                prepared,
                settings,
            })),
        )
    }

    /// What came of the reload [`reload`](Self::reload) last applied.
    pub(crate) fn reloaded(&mut self, result: Result<Reconfigured, EngineError>) {
        match (result, self.pending.take()) {
            (Ok(_), Some(manifest)) => self.running = manifest,
            (Err(error), _) => {
                if let Some(offer) = self.offers.last_mut() {
                    offer.outcome = Offered::Failed(error.to_string());
                }
            }
            _ => {}
        }
    }
}

/// When a classified change applies, as `aw-command` says it.
fn applies(classification: &Classification) -> AppliesAt {
    if !classification.restart.is_empty() {
        AppliesAt::Restart
    } else if classification.applies_mid_turn() {
        AppliesAt::NextStep
    } else {
        AppliesAt::NextTurn
    }
}

/// The names the host keeps, as a session built without settings has them.
fn reserved() -> Reserved {
    Reserved {
        flags: Vec::new(),
        commands: Builtin::ALL.iter().map(|builtin| builtin.name().to_string()).collect(),
    }
}
