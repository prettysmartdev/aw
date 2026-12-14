//! Reloading a running agent's manifest: what triggers a reload, how it is
//! classified, and when it needs the user's approval.
//!
//! Every reload, whatever asked for it, runs the same steps at the turn
//! boundary: read and resolve the manifest, classify it against the one
//! running (`aw_data::manifest::classify`), ask the user before anything is
//! fetched when it widens, fetch and compile, classify again now the hooks'
//! kinds are known, and hand the result to the session to swap in. A
//! reload that fails, is refused or is declined leaves the running agent
//! as it was; the file on disk stays as edited.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aw_data::manifest::ManifestHistory;
use aw_data::manifest::{Class, Classification, classify};
use aw_data::{Defaults, Lockfile, ProcessEnv, ResolvedManifest};
use aw_engine::{LockPolicy, Reconfigured, Reload, ReloadTrigger, Runtime, TurnBoundary};
use futures::future::LocalBoxFuture;

use crate::error::AwError;
use crate::frontend::{Notice, Status, StatusKind};
use crate::prepare::prepare;
use crate::run::RunFrontend;
use crate::settings::settings_of;
use crate::target::ManifestTarget;
use crate::terminal_state::SharedStates;

/// Asks the user whether to apply a reload that widens what the agent can
/// do. The chat frontend draws it: never a prompt hook, which is a
/// component, and never a gate or a remembered answer.
pub trait ReloadApproval {
    /// Shows `request`'s lines, then its diff with removals and additions
    /// marked, then asks its question. True only when the user answers
    /// yes; anything else, and a terminal that cannot be read, is no.
    fn approve<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, bool> {
        let _ = request;
        Box::pin(async { false })
    }
}

/// A widening reload, worded for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// What is asked about, one sentence.
    pub title: String,
    /// Every change, one line each, the widening ones marked.
    pub changes: Vec<ApprovalLine>,
    /// The unified diff of the manifest file.
    pub diff: String,
    /// The question, answered yes or no: `Apply?`.
    pub question: String,
}

/// One line of an [`ApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalLine {
    /// The change: `mcp-github: http api.github.com:443 (new)`.
    pub text: String,
    /// Whether it widens what the agent can do.
    pub widening: bool,
}

impl ApprovalRequest {
    fn of(classification: &Classification) -> Self {
        Self {
            title: "The manifest changed. These changes widen what the agent can do:".to_string(),
            changes: classification
                .changes
                .iter()
                .map(|change| ApprovalLine {
                    text: change.to_string(),
                    widening: change.class == Class::Widening,
                })
                .collect(),
            diff: classification.diff.clone(),
            question: "Apply?".to_string(),
        }
    }
}

/// What a running session needs to reload its manifest: where the manifest
/// comes from, how it was set up, and the manifest it runs now.
pub(crate) struct Reloader<'r> {
    pub(crate) runtime: &'r Runtime,
    pub(crate) env: ProcessEnv,
    pub(crate) target: ManifestTarget,
    pub(crate) defaults: Defaults,
    pub(crate) flags: BTreeMap<String, String>,
    /// Whether a person chats at the terminal and can approve.
    pub(crate) chat: bool,
    /// The manifest the session runs, as resolved from the file, lock pins
    /// read: what the next reload is classified against.
    pub(crate) running: ResolvedManifest,
    /// Where reloads wait for the turn boundary.
    pub(crate) boundary: Arc<TurnBoundary>,
    /// What aw itself last wrote to the manifest and its lock, which the
    /// watcher does not take for a change.
    pub(crate) writes: Arc<HostWrites>,
    /// Edits made through `aw:host/manifest` since the running manifest
    /// was loaded, written and approved, waiting for the turn boundary.
    pub(crate) staged: Option<Staged>,
    /// The staged edits the reload [`reload`](Self::reload) returned
    /// carries, undone if it does not apply.
    applying: Option<Staged>,
    /// The manifest a reload handed to the session, and what to say once
    /// it applies.
    pending: Option<(ResolvedManifest, String, ReloadTrigger)>,
    /// What the terminal is told of the session's state.
    terminal: SharedStates,
}

/// Edits written through `aw:host/manifest`, not yet running.
#[derive(Debug, Clone)]
pub(crate) struct Staged {
    /// The file as the last edit wrote it.
    pub(crate) text: String,
    /// The widening changes, relative to the running manifest, the user
    /// approved for these edits.
    pub(crate) approved: BTreeSet<String>,
    /// The manifest file and its lock before the first of these edits.
    pub(crate) before: (String, Option<Vec<u8>>),
    /// The history backups these edits saved.
    pub(crate) backups: Vec<u64>,
    /// The manifest these edits make, with each hook's kinds known.
    pub(crate) manifest: ResolvedManifest,
}

/// The contents of the manifest and its lock as aw itself last wrote them.
#[derive(Debug, Default)]
pub(crate) struct HostWrites(std::sync::Mutex<Option<Vec<Option<Vec<u8>>>>>);

impl HostWrites {
    /// Records `files` as they are now: aw just wrote them.
    pub(crate) fn record(&self, files: &[PathBuf]) {
        let contents = files.iter().map(|file| std::fs::read(file).ok()).collect();
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(contents);
    }

    /// Whether `contents` are what aw last wrote.
    fn wrote(&self, contents: &[Option<Vec<u8>>]) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref()
            .is_some_and(|written| written == contents)
    }
}

/// How the user is asked about a widening change, and told of a no.
pub(crate) struct Ask {
    /// The prompt's first line.
    pub(crate) title: String,
    /// What is shown when the user declines.
    pub(crate) declined: &'static str,
}

impl Ask {
    fn reload() -> Self {
        Self {
            title: "The manifest changed. These changes widen what the agent can do:".to_string(),
            declined: "manifest reload declined; the agent runs as before",
        }
    }
}

/// What came of getting a manifest ready to run.
pub(crate) enum Staging {
    /// It runs as the running manifest does: nothing to reload.
    Unchanged(Box<ResolvedManifest>),
    /// The user declined it.
    Declined,
    /// Ready to swap in, with what it changes.
    Ready(Box<Reload>, Classification),
}

impl<'r> Reloader<'r> {
    #[allow(clippy::too_many_arguments, reason = "the parts of a run a reload needs")]
    pub(crate) fn new(
        runtime: &'r Runtime,
        env: ProcessEnv,
        target: ManifestTarget,
        defaults: Defaults,
        flags: BTreeMap<String, String>,
        chat: bool,
        running: ResolvedManifest,
        boundary: Arc<TurnBoundary>,
        writes: Arc<HostWrites>,
    ) -> Self {
        Self {
            runtime,
            env,
            target,
            defaults,
            flags,
            chat,
            running,
            boundary,
            writes,
            staged: None,
            applying: None,
            pending: None,
            terminal: SharedStates::default(),
        }
    }

    /// Reports to `states` while aw asks the user to approve a change.
    pub(crate) fn reporting(mut self, states: SharedStates) -> Self {
        self.terminal = states;
        self
    }

    /// What runs once `manifest`, which [`stage`](Self::stage) found
    /// unchanged, takes the running one's place: it with the running hooks'
    /// kinds, as staging may find it unchanged before anything is fetched
    /// and bound; else the running manifest.
    pub(crate) fn unchanged(&self, mut manifest: ResolvedManifest) -> ResolvedManifest {
        if manifest.is_bound() {
            return manifest;
        }
        match manifest.bind_kinds_from(&self.running) {
            Ok(()) => manifest,
            Err(_) => self.running.clone(),
        }
    }

    /// The manifest to reload to, after asking the user if it widens; none
    /// when nothing changed or the reload did not go ahead, which
    /// `frontend` has been told.
    pub(crate) async fn reload(&mut self, trigger: ReloadTrigger, frontend: &mut dyn RunFrontend) -> Option<Reload> {
        let reload = match self.prepare(trigger, frontend).await {
            Ok(reload) => reload,
            Err(error) => {
                frontend.notice(Notice::Error(error));
                None
            }
        };
        if reload.is_none() {
            self.roll_back(frontend);
        }
        reload
    }

    async fn prepare(
        &mut self,
        trigger: ReloadTrigger,
        frontend: &mut dyn RunFrontend,
    ) -> Result<Option<Reload>, AwError> {
        let failed = |cause: AwError| AwError::ReloadFailed { cause: Box::new(cause) };
        let manifest = self
            .target
            .resolve_with(&self.env, self.defaults.clone())
            .map_err(failed)?;
        // Edits aw wrote itself were approved when they were made: the
        // same file is the same change, not a second one.
        let staged = self.staged.take();
        let mut approved = match &staged {
            Some(staged) if staged.text == manifest.text() => {
                self.applying = Some(staged.clone());
                staged.approved.clone()
            }
            _ => BTreeSet::new(),
        };
        let lock_path = manifest.lock_path();
        let mut lock = Lockfile::load(&lock_path).map_err(|error| failed(error.into()))?;
        match self
            .stage(manifest, &mut lock, &mut approved, Ask::reload(), frontend)
            .await
        {
            Ok(Staging::Unchanged(manifest)) => {
                self.running = self.unchanged(*manifest);
                frontend.status(reloaded("no changes", trigger));
                self.applying = None;
                Ok(None)
            }
            Ok(Staging::Declined) => Ok(None),
            Ok(Staging::Ready(reload, late)) => {
                if reload.prepared.lock_changed() {
                    lock.save(&lock_path).map_err(|error| failed(error.into()))?;
                }
                self.pending = Some((reload.manifest.clone(), summary(&late), trigger));
                Ok(Some(*reload))
            }
            Err(error @ AwError::ReloadRefused { .. }) => Err(error),
            Err(error) => Err(failed(error)),
        }
    }

    /// Gets `manifest` ready to run in place of the running one: classifies
    /// it, asks the user about widening changes not in `approved` (or
    /// refuses them without a chat) before anything is fetched, fetches
    /// and compiles its components, pinning them in `lock`, and classifies
    /// again now each hook's kinds are known. Adds what the user approves
    /// to `approved`.
    pub(crate) async fn stage(
        &mut self,
        mut manifest: ResolvedManifest,
        lock: &mut Lockfile,
        approved: &mut BTreeSet<String>,
        ask: Ask,
        frontend: &mut dyn RunFrontend,
    ) -> Result<Staging, AwError> {
        manifest.pin(lock);
        // Before anything is fetched: a widening change, such as a new
        // registry, is approved first.
        let early = classify(&self.running, &manifest);
        if early.is_empty() {
            return Ok(Staging::Unchanged(Box::new(manifest)));
        }
        restart(&early)?;
        if !self.approve(&early, approved, &ask, frontend).await? {
            return Ok(Staging::Declined);
        }

        let prepared = prepare(
            self.runtime,
            &mut manifest,
            &self.env,
            lock,
            LockPolicy::Verify,
            frontend,
        )
        .await?;
        manifest.pin(lock);
        let settings = settings_of(&manifest, &prepared, &self.flags)?;

        // The hooks' kinds are known now: what each new hook is decides
        // its class.
        let late = classify(&self.running, &manifest);
        if late.is_empty() {
            return Ok(Staging::Unchanged(Box::new(manifest)));
        }
        restart(&late)?;
        if !self.approve(&late, approved, &ask, frontend).await? {
            return Ok(Staging::Declined);
        }
        Ok(Staging::Ready(
            Box::new(Reload {
                manifest,
                prepared,
                settings,
            }),
            late,
        ))
    }

    /// Asks the user to approve `classification`'s widening changes that
    /// are not in `approved`, or refuses them without a chat. Records the
    /// changes approved. True when nothing is left to approve.
    async fn approve(
        &mut self,
        classification: &Classification,
        approved: &mut BTreeSet<String>,
        ask: &Ask,
        frontend: &mut dyn RunFrontend,
    ) -> Result<bool, AwError> {
        if !classification
            .widening()
            .any(|change| !approved.contains(&change.to_string()))
        {
            return Ok(true);
        }
        if !self.chat {
            return Err(AwError::ReloadRefused {
                changes: classification.widening().map(ToString::to_string).collect(),
            });
        }
        let mut request = ApprovalRequest::of(classification);
        request.title.clone_from(&ask.title);
        self.terminal.borrow_mut().asking(frontend);
        let approved_now = frontend.approve(&request).await;
        self.terminal.borrow_mut().answered(frontend);
        if approved_now {
            approved.extend(classification.widening().map(ToString::to_string));
            Ok(true)
        } else {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: ask.declined.to_string(),
                detail: None,
            });
            Ok(false)
        }
    }

    /// Reports what came of the reload [`reload`](Self::reload) returned.
    pub(crate) fn reloaded(
        &mut self,
        result: Result<Reconfigured, aw_engine::EngineError>,
        frontend: &mut dyn RunFrontend,
    ) {
        let pending = self.pending.take();
        match result {
            Ok(_) => {
                self.applying = None;
                if let Some((manifest, summary, trigger)) = pending {
                    self.terminal
                        .borrow_mut()
                        .reconfigure(manifest.terminal(), manifest.label(), frontend);
                    self.running = manifest;
                    frontend.status(reloaded(&summary, trigger));
                }
            }
            Err(error) => {
                frontend.notice(Notice::Error(AwError::ReloadFailed {
                    cause: Box::new(error.into()),
                }));
                self.roll_back(frontend);
            }
        }
    }

    /// Puts the manifest file and its lock back as they were before edits
    /// made through `aw:host/manifest` that could not apply, so nothing
    /// changed, and drops their backups.
    fn roll_back(&mut self, frontend: &mut dyn RunFrontend) {
        let Some(staged) = self.applying.take() else {
            return;
        };
        let path = self.running.manifest_path().to_path_buf();
        let lock_path = self.running.lock_path();
        let (text, lock) = &staged.before;
        let restored = aw_data::write_atomic(&path, text.as_bytes())
            .map_err(AwError::io("write", &path))
            .and_then(|()| match lock {
                Some(bytes) => aw_data::write_atomic(&lock_path, bytes).map_err(AwError::io("write", &lock_path)),
                None => match std::fs::remove_file(&lock_path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        Err(AwError::io("remove", &lock_path)(error))
                    }
                    _ => Ok(()),
                },
            });
        self.writes.record(&[path.clone(), lock_path]);
        let history = ManifestHistory::new(self.running.paths().state_dir(), &path);
        for backup in &staged.backups {
            let _ = history.remove(*backup);
        }
        match restored {
            Ok(()) => frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: "the manifest edits were undone; the agent runs as before".to_string(),
                detail: None,
            }),
            Err(error) => frontend.notice(Notice::Error(error)),
        }
    }
}

/// The line that says a reload ran: what came of it, and what started it,
/// so a reload the user did not ask for is never silent.
fn reloaded(summary: &str, trigger: ReloadTrigger) -> Status {
    Status {
        kind: StatusKind::Reloaded,
        subject: None,
        text: format!("manifest reloaded: {summary}"),
        detail: Some(trigger_text(trigger).to_string()),
    }
}

/// What started a reload, in a few words.
fn trigger_text(trigger: ReloadTrigger) -> &'static str {
    match trigger {
        ReloadTrigger::Watcher => "changed on disk",
        ReloadTrigger::Command => "/reload",
        ReloadTrigger::Signal => "SIGHUP",
        ReloadTrigger::Manifest => "hook edit",
        _ => "reload",
    }
}

/// Refuses a change a running session cannot take on.
fn restart(classification: &Classification) -> Result<(), AwError> {
    if classification.restart.is_empty() {
        return Ok(());
    }
    Err(AwError::from(aw_engine::EngineError::NeedsRestart {
        reasons: classification.restart.clone(),
    }))
}

/// What a reload did, in a few words: `retry added to model`.
fn summary(classification: &Classification) -> String {
    let hooks: Vec<String> = classification.hooks.iter().map(ToString::to_string).collect();
    if !hooks.is_empty() {
        return hooks.join(", ");
    }
    classification
        .changes
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// How often the watcher looks at the manifest and its lock.
const POLL: Duration = Duration::from_millis(200);

/// Watches `files` and queues a reload on `boundary` each time one changes
/// and then stays the same for one poll, so a save in several writes makes
/// one reload. Never returns.
///
/// Files as aw itself last wrote them (`writes`), through
/// `aw:host/manifest`, are not a change: that edit has queued its own
/// reload, approved when it was made.
pub(crate) async fn watch(files: Vec<PathBuf>, boundary: Arc<TurnBoundary>, writes: Arc<HostWrites>) {
    let read = || files.iter().map(|file| std::fs::read(file).ok()).collect::<Vec<_>>();
    let mut seen = read();
    let mut changed: Option<Vec<Option<Vec<u8>>>> = None;
    loop {
        tokio::time::sleep(POLL).await;
        let now = read();
        match changed.take() {
            Some(last) if last == now => {
                if !writes.wrote(&now) {
                    boundary.reload(ReloadTrigger::Watcher);
                }
                seen = now;
            }
            _ if now != seen => changed = Some(now),
            _ => {}
        }
    }
}

/// Whether `file` can be watched: it can be read now.
pub(crate) fn check_watchable(file: &std::path::Path) -> Result<(), AwError> {
    std::fs::metadata(file)
        .map(|_| ())
        .map_err(|source| AwError::WatchFailed {
            path: file.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_requests_mark_the_widening_lines() {
        let classification = Classification {
            class: Class::Widening,
            changes: vec![
                aw_data::manifest::Change {
                    hook: Some("mcp".to_string()),
                    class: Class::Widening,
                    text: "http api.github.com:443 (new)".to_string(),
                },
                aw_data::manifest::Change {
                    hook: Some("llm".to_string()),
                    class: Class::Neutral,
                    text: "config model changed".to_string(),
                },
            ],
            hooks: Vec::new(),
            restart: Vec::new(),
            diff: "--- aw.toml\n+++ aw.toml\n".to_string(),
        };
        let request = ApprovalRequest::of(&classification);
        assert_eq!(request.question, "Apply?");
        assert_eq!(
            request.changes,
            [
                ApprovalLine {
                    text: "mcp: http api.github.com:443 (new)".to_string(),
                    widening: true
                },
                ApprovalLine {
                    text: "llm: config model changed".to_string(),
                    widening: false
                }
            ]
        );
        assert_eq!(
            summary(&classification),
            "mcp: http api.github.com:443 (new), llm: config model changed"
        );
    }

    #[test]
    fn every_reload_says_what_started_it() {
        let cases = [
            (ReloadTrigger::Watcher, "changed on disk"),
            (ReloadTrigger::Command, "/reload"),
            (ReloadTrigger::Signal, "SIGHUP"),
            (ReloadTrigger::Manifest, "hook edit"),
        ];
        for (trigger, detail) in cases {
            let status = reloaded("no changes", trigger);
            assert_eq!(status.kind, StatusKind::Reloaded);
            assert_eq!(status.text, "manifest reloaded: no changes");
            assert_eq!(status.detail.as_deref(), Some(detail));
        }
    }

    #[test]
    fn a_change_to_the_driver_needs_a_restart() {
        let classification = Classification {
            class: Class::Neutral,
            changes: Vec::new(),
            hooks: Vec::new(),
            restart: vec!["the driver `driver` changes".to_string()],
            diff: String::new(),
        };
        let error = restart(&classification).unwrap_err();
        assert_eq!(error.code(), "AW0231");
        assert_eq!(error.help().as_deref(), Some("restart aw to load the changed manifest"));
    }
}
