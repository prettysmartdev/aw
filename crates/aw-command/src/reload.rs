//! Reloading a running agent's manifest: what triggers a reload, how it is
//! classified, and when it needs the user's approval.
//!
//! Every reload, whatever asked for it, runs the same steps at a boundary:
//! read and resolve the manifest, classify it against the one running
//! (`aw_data::manifest::classify`), ask the user before anything is
//! fetched when it widens, fetch and compile, classify again now the hooks'
//! kinds are known, and hand the result to the session to swap in. A
//! reload that fails, is refused or is declined leaves the running agent
//! as it was; the file on disk stays as edited.
//!
//! The turn boundary takes any change a running session can. A step
//! boundary, which the driver offers between the steps of a turn, takes
//! only a change to model, context, tools and gate hooks
//! (`Classification::applies_mid_turn`): anything else is deferred whole,
//! said once, and applies at the turn boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use aw_data::manifest::ManifestHistory;
use aw_data::manifest::{Class, Classification, HookDelta, classify};
use aw_data::{Defaults, FileAction, Lockfile, ProcessEnv, ResolvedManifest};
use aw_engine::{
    Boundary, LockPolicy, Reconfigured, Reload, ReloadAnswer, ReloadTrigger, Runtime, TerminalError, TurnBoundary,
};
use futures::future::LocalBoxFuture;

use crate::chat::ChatTurns;
use crate::error::AwError;
use crate::fork::EditsTo;
use crate::frontend::{Notice, Status, StatusKind};
use crate::prepare::prepare;
use crate::run::RunFrontend;
use crate::settings::settings_of;
use crate::target::ManifestTarget;
use crate::terminal_state::SharedStates;
use crate::trust::{ApprovedAs, LoadedPlugins};

/// Asks the user whether to apply a reload that widens what the agent can
/// do. The chat frontend draws it: never a prompt hook, which is a
/// component, and never a gate or a remembered answer.
pub trait ReloadApproval {
    /// Shows `request`'s lines, then its diff with removals and additions
    /// marked, then asks its question. Yes takes two keys, so one key
    /// typed for the chat cannot give it: `y` shows `request.confirm` on
    /// the question's line, then Enter applies, another `y` changes
    /// nothing and any other key returns to the question unanswered. At
    /// the question any other key, Enter alone included, is no, as is a
    /// terminal that cannot be read.
    fn approve<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, Result<bool, TerminalError>> {
        let _ = request;
        Box::pin(async { Ok(false) })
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
    /// What a question answered by keys shows on its line once `y` is
    /// pressed, until Enter confirms it or another key takes it back. A
    /// question answered by a whole line shows none.
    pub confirm: String,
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
                    // What is asked must be what is there: a path or a
                    // line of the file may hold escape sequences.
                    text: aw_data::visible(&change.to_string()),
                    widening: change.class == Class::Widening,
                })
                .collect(),
            diff: aw_data::visible_lines(&classification.diff),
            question: "Apply?".to_string(),
            confirm: "yes: press Enter to apply, any other key to go back".to_string(),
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
    /// Where reloads wait for the next eligible boundary.
    pub(crate) boundary: Arc<TurnBoundary>,
    /// What aw itself last wrote to the manifest and its lock, which the
    /// watcher does not take for a change.
    pub(crate) writes: Arc<HostWrites>,
    /// The files the watcher looks at: those of the running manifest.
    pub(crate) watched: Arc<WatchedFiles>,
    /// Edits made through `aw:host/manifest` since the running manifest
    /// was loaded, written and approved, waiting to apply.
    pub(crate) staged: Option<Staged>,
    /// Where those edits are written.
    pub(crate) edits_to: EditsTo,
    /// Whose approval record the session's hooks are checked against.
    pub(crate) approved_as: ApprovedAs,
    /// The plugins whose pins the session's hooks are checked against.
    pub(crate) plugins: LoadedPlugins,
    /// The staged edits the reload [`reload`](Self::reload) returned
    /// carries, undone if it does not apply.
    applying: Option<Staged>,
    /// The manifest a reload handed to the session, and what to say once
    /// it applies.
    pending: Option<(ResolvedManifest, String, ReloadTrigger)>,
    /// The change a step boundary left for the turn boundary, if one
    /// waits.
    pub(crate) deferred: Option<Deferred>,
    /// What the terminal is told of the session's state.
    terminal: SharedStates,
    turns: Option<ChatTurns>,
}

/// Edits written through `aw:host/manifest`, not yet running.
#[derive(Debug, Clone)]
pub(crate) struct Staged {
    /// The file as the last edit wrote it.
    pub(crate) text: String,
    /// Pins approved with this exact edit.
    pub(crate) lock: Lockfile,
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

/// A change that waits for the turn boundary, as a step boundary found it.
pub(crate) struct Deferred {
    text: String,
    lock: Lockfile,
    /// A late deferral keeps the verified components and the exact
    /// change approved by the user until the turn boundary.
    ready: Option<Box<Reload>>,
    line: String,
}

/// The contents of the manifest and its lock as aw itself last wrote them.
#[derive(Debug, Default)]
pub(crate) struct HostWrites(std::sync::Mutex<Option<Vec<Option<Vec<u8>>>>>);

impl HostWrites {
    /// Remember exactly what aw wrote, even if another edit has already
    /// landed on disk by the time the watcher looks.
    pub(crate) fn record(&self, text: &str, lock: Option<Vec<u8>>) {
        let contents = vec![Some(text.as_bytes().to_vec()), lock];
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(contents);
    }

    /// Whether `contents` are what aw last wrote.
    fn wrote(&self, contents: &[Option<&[u8]>]) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .is_some_and(|written| written.iter().map(Option::as_deref).eq(contents.iter().copied()))
    }
}

/// The files whose changes reload the session, shared by the watcher and
/// the [`Reloader`], which replaces them when another manifest runs.
#[derive(Debug)]
pub(crate) struct WatchedFiles(std::sync::Mutex<Vec<PathBuf>>);

impl WatchedFiles {
    fn of(manifest: &ResolvedManifest) -> Self {
        Self(std::sync::Mutex::new(Self::list(manifest)))
    }

    /// `manifest`'s file, its lock, then its plugins' files.
    fn list(manifest: &ResolvedManifest) -> Vec<PathBuf> {
        let mut files = vec![manifest.manifest_path().to_path_buf(), manifest.lock_path()];
        files.extend(manifest.plugin_files());
        files
    }

    /// Watches the files of `manifest` from the watcher's next look on.
    fn replace(&self, manifest: &ResolvedManifest) {
        *self.lock() = Self::list(manifest);
    }

    #[cfg(test)]
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// A referenced file whose contents are not those the user approved.
struct ChangedFile {
    /// Its host path.
    path: String,
    /// The SHA-256 of its contents as read for the question.
    digest: String,
    /// What it starts, as the question shows it.
    lines: Vec<ApprovalLine>,
}

impl ChangedFile {
    /// Identifies these contents of the file among what was approved.
    fn key(&self) -> String {
        format!("{} {}", self.path, self.digest)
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

/// Builds a [`Reloader`].
pub(crate) struct ReloaderBuilder<'r> {
    reloader: Reloader<'r>,
}

impl<'r> ReloaderBuilder<'r> {
    /// Resolves the manifest with `defaults` instead of the release's
    /// default hooks.
    pub(crate) fn defaults(mut self, defaults: Defaults) -> Self {
        self.reloader.defaults = defaults;
        self
    }

    /// Sets the hooks' settings with `flags`, as the run was started.
    pub(crate) fn flags(mut self, flags: BTreeMap<String, String>) -> Self {
        self.reloader.flags = flags;
        self
    }

    /// Whether a person chats at the terminal and can approve.
    pub(crate) fn chat(mut self, chat: bool) -> Self {
        self.reloader.chat = chat;
        self
    }

    /// Queues reloads on the session's `boundary`.
    pub(crate) fn boundary(mut self, boundary: Arc<TurnBoundary>) -> Self {
        self.reloader.boundary = boundary;
        self
    }

    /// Writes edits to a fork, made at the first of them, instead of the
    /// running manifest (`--fork`).
    pub(crate) fn fork(mut self, fork: bool) -> Self {
        if fork {
            self.reloader.edits_to = EditsTo::NewFork;
        }
        self
    }

    /// Shares the manifest whose approval record the session's guard reads.
    pub(crate) fn approved_as(mut self, approved_as: ApprovedAs) -> Self {
        self.reloader.approved_as = approved_as;
        self
    }

    /// Shares the plugins whose pins the session's guard checks.
    pub(crate) fn plugins(mut self, plugins: LoadedPlugins) -> Self {
        self.reloader.plugins = plugins;
        self
    }

    /// Reports to `states` while aw asks the user to approve a change.
    pub(crate) fn reporting(mut self, states: SharedStates, turns: ChatTurns) -> Self {
        self.reloader.terminal = states;
        self.reloader.turns = Some(turns);
        self
    }

    pub(crate) fn build(self) -> Reloader<'r> {
        self.reloader
    }
}

impl<'r> Reloader<'r> {
    /// Starts building the reloader of a session that runs `running`, as
    /// `target` selects it in `env`.
    pub(crate) fn builder(
        runtime: &'r Runtime,
        env: ProcessEnv,
        target: ManifestTarget,
        running: ResolvedManifest,
    ) -> ReloaderBuilder<'r> {
        ReloaderBuilder {
            reloader: Self {
                runtime,
                defaults: Defaults::builtin(&env),
                env,
                target,
                flags: BTreeMap::new(),
                chat: false,
                boundary: Arc::new(TurnBoundary::default()),
                writes: Arc::new(HostWrites::default()),
                watched: Arc::new(WatchedFiles::of(&running)),
                edits_to: EditsTo::default(),
                approved_as: ApprovedAs::of(&running),
                plugins: LoadedPlugins::of(&running),
                running,
                staged: None,
                applying: None,
                pending: None,
                deferred: None,
                terminal: SharedStates::default(),
                turns: None,
            },
        }
    }

    /// From now on the session runs `manifest`: the next reload is
    /// classified against it, and its files are the ones watched.
    pub(crate) fn now_runs(&mut self, manifest: ResolvedManifest) {
        self.watched.replace(&manifest);
        self.plugins.set(&manifest);
        self.running = manifest;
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

    /// What to do with a reload that reached `boundary`: the manifest to
    /// reload to, after asking the user if it widens; that nothing changes,
    /// when nothing changed or the reload did not go ahead, which
    /// `frontend` has been told; or, at a step boundary, that the change
    /// waits for the turn boundary, which `frontend` is told once.
    pub(crate) async fn reload(
        &mut self,
        trigger: ReloadTrigger,
        boundary: Boundary,
        frontend: &mut dyn RunFrontend,
    ) -> ReloadAnswer {
        let answer = match self.prepare(trigger, boundary, frontend).await {
            Ok(answer) => answer,
            Err(error) => {
                frontend.notice(Notice::Error(error));
                ReloadAnswer::Unchanged
            }
        };
        match &answer {
            // Nothing is rolled back: the change is still to come.
            ReloadAnswer::Deferred => {}
            ReloadAnswer::Unchanged => {
                self.deferred = None;
                self.roll_back(frontend);
            }
            ReloadAnswer::Apply(reload) => {
                self.deferred = None;
                // The session may make instances of its hooks while it
                // takes them on, before `reloaded` says it has.
                self.plugins.set(&reload.manifest);
            }
        }
        answer
    }

    async fn prepare(
        &mut self,
        trigger: ReloadTrigger,
        boundary: Boundary,
        frontend: &mut dyn RunFrontend,
    ) -> Result<ReloadAnswer, AwError> {
        let failed = |cause: AwError| AwError::ReloadFailed { cause: Box::new(cause) };
        let mut manifest = self
            .target
            .resolve_with(&self.env, self.defaults.clone())
            .map_err(failed)?;
        let text = manifest.text().to_string();
        let lock_path = manifest.lock_path();
        let mut lock = Lockfile::load(&lock_path).map_err(|error| failed(error.into()))?;
        manifest.pin(&lock);

        // A description like "has new bytes" does not identify the bytes.
        // Reuse an approval only for the same manifest and pins.
        let staged = self
            .staged
            .take()
            .filter(|edit| edit.text == text && edit.lock == lock && edit.manifest.plugins() == manifest.plugins());
        if let Some(deferred) = &mut self.deferred
            && deferred.text == text
            && deferred.lock == lock
            && let Some(ready) = &deferred.ready
            && ready.manifest.plugins() == manifest.plugins()
            && classify(&ready.manifest, &manifest).is_empty()
        {
            if boundary == Boundary::Step {
                self.staged = staged;
                return Ok(ReloadAnswer::Deferred);
            }
            if let Some(reload) = deferred.ready.take() {
                self.applying = staged;
                let changes = classify(&self.running, &reload.manifest);
                self.pending = Some((reload.manifest.clone(), summary(&changes), trigger));
                return Ok(ReloadAnswer::Apply(reload));
            }
        }
        if boundary == Boundary::Step {
            // Check the whole batch before asking or fetching. A staged
            // edit already knows the kinds its components export.
            let early = classify(&self.running, staged.as_ref().map_or(&manifest, |edit| &edit.manifest));
            if !early.applies_mid_turn() {
                self.staged = staged;
                return Ok(self.defer(text, lock, None, &early, frontend));
            }
        }
        let mut approved = staged.as_ref().map(|edit| edit.approved.clone()).unwrap_or_default();
        self.applying = staged;
        match self
            .stage(manifest, &mut lock, &mut approved, Ask::reload(), frontend)
            .await
        {
            Ok(Staging::Unchanged(manifest)) => {
                let manifest = self.unchanged(*manifest);
                self.now_runs(manifest);
                frontend.status(reloaded("no changes", trigger));
                self.applying = None;
                Ok(ReloadAnswer::Unchanged)
            }
            Ok(Staging::Declined) => Ok(ReloadAnswer::Unchanged),
            Ok(Staging::Ready(reload, late)) => {
                if reload.prepared.lock_changed() {
                    lock.save(&lock_path, reload.manifest.links())
                        .map_err(|error| failed(error.into()))?;
                    // Do not let the watcher queue another reload for
                    // the pins we just wrote.
                    self.writes.record(&text, Some(lock.to_toml().into_bytes()));
                }
                if boundary == Boundary::Step && !late.applies_mid_turn() {
                    self.staged = self.applying.take();
                    return Ok(self.defer(text, lock, Some(reload), &late, frontend));
                }
                self.pending = Some((reload.manifest.clone(), summary(&late), trigger));
                Ok(ReloadAnswer::Apply(reload))
            }
            Err(error @ AwError::ReloadRefused { .. }) => Err(error),
            Err(error) => Err(failed(error)),
        }
    }

    /// Leaves the change `classification` describes, read from the
    /// manifest file `text`, for the turn boundary, and says so unless the
    /// same line was the last thing said of a change that still waits.
    fn defer(
        &mut self,
        text: String,
        lock: Lockfile,
        ready: Option<Box<Reload>>,
        classification: &Classification,
        frontend: &mut dyn RunFrontend,
    ) -> ReloadAnswer {
        let line = deferral(classification);
        if self
            .deferred
            .as_ref()
            .is_none_or(|deferred| deferred.line != line || deferred.text != text || deferred.lock != lock)
        {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: line.clone(),
                detail: None,
            });
        }
        self.deferred = Some(Deferred {
            text,
            lock,
            ready,
            line,
        });
        ReloadAnswer::Deferred
    }

    /// Gets `manifest` ready to run in place of the running one: checks its
    /// plugins against the pins in `lock`, classifies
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
        // Before any question, and even when nothing else changed: a
        // plugin's hook reads the plugin's files, which its config only
        // names.
        manifest.verify_plugins(lock)?;
        // Before anything is fetched: a widening change, such as a new
        // registry, is approved first.
        let early = classify(&self.running, &manifest);
        // A hook reads the file its config names each time it starts: new
        // contents are asked about like any widening, and a hook does not
        // start with them until the user said yes (`trust::guard`).
        let files = self.changed_files(&manifest);
        if early.is_empty() {
            // Nothing to reload, but this is where the user approves a
            // file that changed under a running agent.
            let ask = Ask {
                title: "A file the manifest names changed. It decides what a hook starts:".to_string(),
                declined: "the changed file was not approved; its hook does not start with it",
            };
            if !self.approve(&early, &files, approved, &ask, frontend).await? {
                return Ok(Staging::Declined);
            }
            return Ok(Staging::Unchanged(Box::new(manifest)));
        }
        restart(&early)?;
        if !self.approve(&early, &files, approved, &ask, frontend).await? {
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
        if !self.approve(&late, &files, approved, &ask, frontend).await? {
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

    /// The files `manifest`'s hooks name (`aw-mcp`'s `file`) whose
    /// contents are not those the user approved, for a manifest that is
    /// approved before it runs (`security.md` rule 26): each with the key
    /// that identifies its contents and the lines that say what it starts.
    fn changed_files(&self, manifest: &ResolvedManifest) -> Vec<ChangedFile> {
        if !manifest.needs_approval() {
            return Vec::new();
        }
        let trusted = aw_data::AwHome::resolve(&self.env)
            .ok()
            .and_then(|home| aw_data::TrustStore::new(&home).approved(manifest.manifest_path()))
            .map(|approved| approved.files)
            .unwrap_or_default();
        crate::trust::referenced(manifest)
            .into_iter()
            .filter(|file| trusted.get(&file.path) != Some(&file.digest))
            .map(|file| {
                let note = if trusted.contains_key(&file.path) {
                    " (changed)"
                } else {
                    " (new)"
                };
                ChangedFile {
                    lines: file.lines(&self.env, note),
                    path: file.path,
                    digest: file.digest,
                }
            })
            .collect()
    }

    /// Asks the user to approve `classification`'s widening changes and
    /// the changed `files` that are not in `approved`, or refuses them
    /// without a chat. Records the changes approved. True when nothing is
    /// left to approve.
    async fn approve(
        &mut self,
        classification: &Classification,
        files: &[ChangedFile],
        approved: &mut BTreeSet<String>,
        ask: &Ask,
        frontend: &mut dyn RunFrontend,
    ) -> Result<bool, AwError> {
        let files: Vec<&ChangedFile> = files.iter().filter(|file| !approved.contains(&file.key())).collect();
        if files.is_empty()
            && !classification
                .widening()
                .any(|change| !approved.contains(&change.to_string()))
        {
            return Ok(true);
        }
        let file_lines = || files.iter().flat_map(|file| file.lines.iter().cloned());
        if !self.chat {
            return Err(AwError::ReloadRefused {
                changes: classification
                    .widening()
                    .map(ToString::to_string)
                    .chain(file_lines().map(|line| line.text))
                    .collect(),
            });
        }
        let mut request = ApprovalRequest::of(classification);
        request.changes.extend(file_lines());
        request.title.clone_from(&ask.title);
        self.terminal.borrow_mut().asking(frontend);
        let approved_now = frontend.approve(&request).await;
        self.terminal.borrow_mut().answered(frontend);
        if let Some(turns) = &self.turns {
            match approved_now {
                Err(TerminalError::Interrupted) => turns.interrupt(),
                Err(TerminalError::Closed) => turns.terminal_closed(),
                _ => {}
            }
        }
        if matches!(approved_now, Ok(true)) {
            approved.extend(classification.widening().map(ToString::to_string));
            approved.extend(files.iter().map(|file| file.key()));
            // Recorded as shown, so the hook may start with these
            // contents and no others.
            crate::trust::approve_files(
                &self.env,
                self.running.manifest_path(),
                files.iter().map(|file| (file.path.clone(), file.digest.clone())),
            );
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
                    self.now_runs(manifest);
                    // What the user allowed while it ran is not asked
                    // about again at the next start.
                    crate::trust::remember(&self.env, &self.running);
                    frontend.status(reloaded(&summary, trigger));
                }
            }
            Err(error) => {
                self.plugins.set(&self.running);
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
        let links = self.running.links();
        let (text, lock) = &staged.before;
        // Only over the file as the edit left it: if someone changed it
        // since, their change stays and is reloaded like any other.
        if std::fs::read_to_string(&path).is_ok_and(|on_disk| on_disk != staged.text) {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: "the manifest edits did not apply; the file changed since, so it is left as it is".to_string(),
                detail: None,
            });
            return;
        }
        let restored = aw_data::rewrite_atomic(&path, text.as_bytes(), links)
            .map_err(AwError::io(FileAction::Write, &path))
            .and_then(|()| match lock {
                Some(bytes) => aw_data::rewrite_atomic(&lock_path, bytes, links)
                    .map_err(AwError::io(FileAction::Write, &lock_path)),
                None => match std::fs::remove_file(&lock_path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        Err(AwError::io(FileAction::Remove, &lock_path)(error))
                    }
                    _ => Ok(()),
                },
            });
        if restored.is_ok() {
            self.writes.record(text, lock.clone());
        }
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

/// The line that says a change waits for the turn boundary:
/// `manifest change waits for the end of the turn: ui changed (output)`.
fn deferral(classification: &Classification) -> String {
    format!(
        "manifest change waits for the end of the turn: {}",
        waiting(classification)
    )
}

/// What a deferred reload changes, in a few words, each hook with the
/// kinds it joins: `ui changed (output)`.
fn waiting(classification: &Classification) -> String {
    let hooks: Vec<String> = classification
        .hooks
        .iter()
        .map(|delta| {
            let known = |hook: &String| classification.kinds.get(hook);
            let kinds = match delta {
                // Its line names its kinds already.
                HookDelta::Added { kinds, .. } if !kinds.is_empty() => return delta.to_string(),
                HookDelta::Added { hook, .. } | HookDelta::Changed { hook } | HookDelta::Moved { hook } => {
                    known(hook).map(|kinds| &kinds.after)
                }
                HookDelta::Removed { hook } => known(hook).map(|kinds| &kinds.before),
            };
            match kinds.filter(|kinds| !kinds.is_empty()) {
                Some(kinds) => {
                    let kinds: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
                    format!("{delta} ({})", kinds.join(", "))
                }
                None => delta.to_string(),
            }
        })
        .collect();
    if !hooks.is_empty() {
        return hooks.join(", ");
    }
    if !classification.changes.is_empty() {
        return summary(classification);
    }
    classification.restart.join(", ")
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

/// How often the watcher looks at the files.
const POLL: Duration = Duration::from_millis(200);

/// A file as the watcher last read it.
#[derive(Debug, Clone)]
struct Seen {
    path: PathBuf,
    /// Its size and modification time; none when they cannot be read.
    stamp: Option<(u64, SystemTime)>,
    /// None when it is not there or cannot be read.
    contents: Option<Arc<[u8]>>,
}

impl Seen {
    /// The file at `path` now, read only if its size or modification time
    /// is not that of `last`.
    fn now(path: PathBuf, last: Option<&Self>) -> Self {
        // Before the contents, so a write in between is seen at the next
        // look.
        let stamp = std::fs::metadata(&path)
            .and_then(|metadata| Ok((metadata.len(), metadata.modified()?)))
            .ok();
        let contents = match last {
            Some(last) if stamp.is_some() && last.stamp == stamp && last.contents.is_some() => last.contents.clone(),
            _ => std::fs::read(&path).ok().map(Arc::from),
        };
        Self { path, stamp, contents }
    }
}

fn contents(files: &[Seen]) -> Vec<Option<&[u8]>> {
    files.iter().map(|file| file.contents.as_deref()).collect()
}

/// Watches the files of `watched` and queues a reload on `boundary` each
/// time one changes and then stays the same for one poll, so a save in
/// several writes makes one reload. A file `watched` gains is watched as it
/// is then. Never returns.
///
/// Files as aw itself last wrote them (`writes`), through
/// `aw:host/manifest`, are not a change: that edit has queued its own
/// reload, approved when it was made.
pub(crate) async fn watch(watched: Arc<WatchedFiles>, boundary: Arc<TurnBoundary>, writes: Arc<HostWrites>) {
    let look = |last: &[Seen]| -> Vec<Seen> {
        let files = watched.lock().clone();
        files
            .into_iter()
            .map(|path| {
                let last = last.iter().find(|seen| seen.path == path);
                Seen::now(path, last)
            })
            .collect()
    };
    let mut last = look(&[]);
    // The contents the session runs with, or a reload is queued for.
    let mut known = last.clone();
    let mut changing = false;
    loop {
        tokio::time::sleep(POLL).await;
        let now = look(&last);
        known = now
            .iter()
            .map(|file| known.iter().find(|seen| seen.path == file.path).unwrap_or(file).clone())
            .collect();
        if contents(&now) == contents(&known) {
            changing = false;
        } else if !changing || contents(&now) != contents(&last) {
            changing = true;
        } else {
            changing = false;
            // The first two files are the manifest and its lock. A
            // simultaneous plugin change still needs a reload.
            let written = contents(&now)
                .split_at_checked(2)
                .is_some_and(|(pair, plugins)| writes.wrote(pair) && contents(&known).get(2..) == Some(plugins));
            if !written {
                boundary.reload(ReloadTrigger::Watcher);
            }
            known.clone_from(&now);
        }
        last = now;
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
pub(crate) mod tests {
    use aw_engine::{FailureReason, InstanceGuard};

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
            kinds: Default::default(),
            aw_changed: false,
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
            kinds: Default::default(),
            aw_changed: false,
        };
        let error = restart(&classification).unwrap_err();
        assert_eq!(error.code(), "AW0231");
        assert_eq!(error.help().as_deref(), Some("restart aw to load the changed manifest"));
    }

    /// Runs the watcher on `files` while `steps` runs with what the
    /// reloader shares with it, and returns `steps`' answer.
    fn watching<T>(files: &[&std::path::Path], steps: impl AsyncFnOnce(&WatchedFiles, &TurnBoundary) -> T) -> T {
        let files = files.iter().map(|file| file.to_path_buf()).collect();
        let watched = Arc::new(WatchedFiles(std::sync::Mutex::new(files)));
        let boundary = Arc::new(TurnBoundary::default());
        block_on(async {
            tokio::select! {
                () = watch(Arc::clone(&watched), Arc::clone(&boundary), Arc::default()) => unreachable!("it never returns"),
                answer = async {
                    tokio::time::sleep(POLL / 2).await;
                    steps(&watched, &boundary).await
                } => answer,
            }
        })
    }

    #[test]
    fn a_file_watched_later_is_no_change_until_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let [manifest, lock, plugin] = ["aw.toml", "aw.lock", "plugin.json"].map(|name| dir.path().join(name));
        std::fs::write(&manifest, "one").unwrap();
        std::fs::write(&plugin, "{}").unwrap();
        watching(&[&manifest, &lock], async |watched, boundary| {
            // Not watched yet.
            std::fs::write(&plugin, r#"{"a": 1}"#).unwrap();
            tokio::time::sleep(POLL * 3).await;
            assert!(!boundary.is_pending());

            watched.lock().push(plugin.clone());
            tokio::time::sleep(POLL * 3).await;
            assert!(!boundary.is_pending(), "watching a file is not a change of it");

            std::fs::write(&plugin, r#"{"a": 1, "b": 2}"#).unwrap();
            tokio::time::sleep(POLL * 5).await;
            assert!(boundary.is_pending());
        });
    }

    #[test]
    fn a_file_saved_with_the_contents_it_had_is_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let [manifest, lock] = ["aw.toml", "aw.lock"].map(|name| dir.path().join(name));
        std::fs::write(&manifest, "one").unwrap();
        watching(&[&manifest, &lock], async |_, boundary| {
            std::fs::write(&manifest, "one").unwrap();
            tokio::time::sleep(POLL * 4).await;
            assert!(!boundary.is_pending());
        });
    }

    #[test]
    fn a_file_is_read_again_only_when_its_size_or_time_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aw.toml");
        let write = |text: &str, modified: SystemTime| {
            std::fs::write(&path, text).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(modified).unwrap();
        };
        let look = |last: &Seen| Seen::now(path.clone(), Some(last));
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);

        let missing = Seen::now(path.clone(), None);
        assert_eq!(missing.contents, None);
        write("one", time);
        let one = look(&missing);
        assert_eq!(one.contents.as_deref(), Some(&b"one"[..]));
        write("two", time);
        assert_eq!(look(&one).contents, one.contents, "not read: nothing says it changed");
        write("two", time + Duration::from_secs(1));
        assert_eq!(look(&one).contents.as_deref(), Some(&b"two"[..]));
        write("three", time);
        assert_eq!(look(&one).contents.as_deref(), Some(&b"three"[..]));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(look(&one).contents, None);
    }

    // Reloads at a boundary, against fixture components (`make guest`).

    use std::future::Future;

    use aw_data::HookKind;
    use aw_data::manifest::{Edit, HookKinds};
    use aw_engine::{AppliesAt, ManifestAnswer, ManifestCall, ManifestRequest};
    use aw_test::{MANIFEST_HEADER, TestHome, fixture, hook};

    use crate::chat::{Console, ConsoleSettings};
    use crate::frontend::Frontend;

    /// Records what a reload shows, and answers its approval prompts.
    #[derive(Default)]
    pub(crate) struct Shown {
        pub(crate) statuses: Vec<Status>,
        pub(crate) errors: Vec<String>,
        pub(crate) approve: bool,
        pub(crate) asked: usize,
        /// What was asked, each time.
        pub(crate) requests: Vec<ApprovalRequest>,
    }

    impl Shown {
        /// The dim lines shown so far.
        pub(crate) fn info(&self) -> Vec<&str> {
            self.lines(StatusKind::Info)
        }

        /// The `manifest reloaded` lines shown so far.
        pub(crate) fn reloads(&self) -> Vec<&str> {
            self.lines(StatusKind::Reloaded)
        }

        pub(crate) fn lines(&self, kind: StatusKind) -> Vec<&str> {
            self.statuses
                .iter()
                .filter(|status| status.kind == kind)
                .map(|status| status.text.as_str())
                .collect()
        }
    }

    impl Frontend for Shown {
        fn status(&mut self, status: Status) {
            self.statuses.push(status);
        }

        fn notice(&mut self, notice: Notice) {
            if let Notice::Error(error) = notice {
                self.errors.push(error.code().to_string());
            }
        }

        fn print(&mut self, _text: &str) {}
    }

    impl ReloadApproval for Shown {
        fn approve<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, Result<bool, TerminalError>> {
            self.asked += 1;
            self.requests.push(request.clone());
            let answer = self.approve;
            Box::pin(async move { Ok(answer) })
        }
    }

    impl crate::trust::TrustFrontend for Shown {}

    impl RunFrontend for Shown {
        fn console(&mut self, _settings: ConsoleSettings) -> Arc<dyn Console> {
            unreachable!("a reload opens no console")
        }
    }

    pub(crate) fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// A driver, a gate, a tools hook and an output hook, each a fixture.
    pub(crate) fn base() -> String {
        format!(
            "{MANIFEST_HEADER}{}{}{}{}",
            hook("driver", "driver", "driver", ""),
            hook("guard", "gate", "gate", ""),
            hook("tools", "tools", "tools", ""),
            hook("ui", "output", "output", ""),
        )
    }

    /// A reloader for a session that runs `base()` from `home`, where a
    /// person chats (`chat`) or not.
    async fn reloader<'r>(home: &TestHome, runtime: &'r Runtime, chat: bool) -> Reloader<'r> {
        let path = home.write("aw.toml", &base());
        let target = ManifestTarget {
            path: Some(path),
            ..ManifestTarget::default()
        };
        reloader_of(home, runtime, chat, target).await
    }

    /// A reloader for a session that runs the manifest `target` selects.
    pub(crate) async fn reloader_of<'r>(
        home: &TestHome,
        runtime: &'r Runtime,
        chat: bool,
        target: ManifestTarget,
    ) -> Reloader<'r> {
        reloader_with(home, runtime, chat, target, Defaults::default()).await
    }

    /// [`reloader_of`], with `defaults` as the release's.
    async fn reloader_with<'r>(
        home: &TestHome,
        runtime: &'r Runtime,
        chat: bool,
        target: ManifestTarget,
        defaults: Defaults,
    ) -> Reloader<'r> {
        let env = home.env();
        let mut running = target.resolve_with(&env, defaults.clone()).unwrap();
        let mut lock = Lockfile::load(&running.lock_path()).unwrap();
        let prepared = prepare(
            runtime,
            &mut running,
            &env,
            &mut lock,
            LockPolicy::Verify,
            &mut Shown::default(),
        )
        .await
        .unwrap();
        if prepared.lock_changed() {
            lock.save(&running.lock_path(), running.links()).unwrap();
        }
        running.pin(&lock);
        Reloader::builder(runtime, env, target, running)
            .defaults(defaults)
            .chat(chat)
            .build()
    }

    /// The guard of a session that `reloader` reloads.
    pub(crate) fn guard_of(reloader: &Reloader<'_>) -> Arc<dyn InstanceGuard> {
        crate::trust::guard(
            &reloader.env,
            &reloader.running,
            &reloader.approved_as,
            &reloader.plugins,
        )
    }

    pub(crate) fn applies(answer: &ReloadAnswer) -> bool {
        matches!(answer, ReloadAnswer::Apply(_))
    }

    #[test]
    fn what_is_asked_shows_escape_sequences_and_invisible_characters_as_text() {
        // A path or a line of the manifest may hold what a terminal would
        // obey or hide: the question shows it as written.
        let classification = Classification {
            changes: vec![
                aw_data::manifest::Change {
                    hook: Some("tools".to_string()),
                    class: Class::Widening,
                    text: "process sh\u{1b}[1A\u{1b}[2K (new)".to_string(),
                },
                aw_data::manifest::Change {
                    hook: None,
                    class: Class::Neutral,
                    text: "source \u{202e}evil\u{200b}".to_string(),
                },
            ],
            diff: "+process = [\"sh\u{1b}[1A\"]\n-name = \"a\u{7}\r\"\n".to_string(),
            class: Class::Widening,
            hooks: Vec::new(),
            restart: Vec::new(),
            kinds: BTreeMap::new(),
            aw_changed: false,
        };
        let request = ApprovalRequest::of(&classification);
        assert_eq!(request.changes[0].text, "tools: process sh\\u{1b}[1A\\u{1b}[2K (new)");
        assert!(request.changes[0].widening);
        assert_eq!(request.changes[1].text, "source \\u{202e}evil\\u{200b}");
        assert!(!request.changes[1].widening);
        // The diff keeps its lines and nothing else a terminal acts on.
        assert_eq!(request.diff.lines().count(), 2);
        assert!(request.diff.starts_with("+process = [\"sh\\u{1b}[1A\"]\n"));
        let shown: Vec<&str> = request
            .changes
            .iter()
            .map(|line| line.text.as_str())
            .chain(request.diff.lines())
            .collect();
        for text in shown {
            assert!(!aw_data::has_hidden(text), "{text:?}");
        }
    }

    #[test]
    fn undoing_edits_leaves_a_file_changed_since_the_edit_alone() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        let before = base();
        let edited = before.replace("name = \"ui\"", "name = \"ui\"\nlimits = { memory_mb = 64 }");
        let theirs = before.replace("name = \"ui\"", "name = \"ui\"\nlimits = { memory_mb = 32 }");
        block_on(async {
            home.write("aw.toml", &before);
            home.trust();
            let mut reloader = reloader_of(&home, &runtime, true, ManifestTarget::default()).await;
            let path = reloader.running.manifest_path().to_path_buf();
            let staged = |reloader: &Reloader| Staged {
                text: edited.clone(),
                lock: Lockfile::default(),
                approved: BTreeSet::new(),
                before: (before.clone(), None),
                backups: Vec::new(),
                manifest: reloader.running.clone(),
            };

            // Someone changed the file after the edit was written: their
            // change stays, and the user is told the edit is not undone.
            std::fs::write(&path, &theirs).unwrap();
            reloader.applying = Some(staged(&reloader));
            let mut shown = Shown::default();
            reloader.roll_back(&mut shown);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
            assert_eq!(
                shown.info(),
                ["the manifest edits did not apply; the file changed since, so it is left as it is"]
            );
            assert!(reloader.applying.is_none());

            // The file as the edit left it goes back to what it was.
            std::fs::write(&path, &edited).unwrap();
            reloader.applying = Some(staged(&reloader));
            let mut shown = Shown::default();
            reloader.roll_back(&mut shown);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            assert_eq!(
                shown.info(),
                ["the manifest edits were undone; the agent runs as before"]
            );
        });
    }

    #[test]
    fn a_reload_asks_about_a_referenced_file_that_changed_since_it_was_approved() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        // A hook that starts programs names a file: its contents decide
        // what runs, so they are part of what the user approved.
        let tools = "name = \"tools\"\nconfig.file = \".mcp.json\"\npermissions = { process = [\"npx\"], fs = [{ host = \"{cwd}\" }] }";
        let manifest = base().replace("name = \"tools\"", tools);
        let narrowed = manifest.replace("name = \"ui\"", "name = \"ui\"\nlimits = { memory_mb = 64 }");
        block_on(async {
            home.write("aw.toml", &manifest);
            home.write(
                ".mcp.json",
                r#"{"mcpServers": {"memory": {"command": "npx", "args": ["memory"]}}}"#,
            );
            // `./aw.toml`, found without being named and approved as it is.
            home.trust();
            let mut reloader = reloader_of(&home, &runtime, true, ManifestTarget::default()).await;
            assert!(reloader.running.needs_approval());

            // The file as approved: a narrowing reload asks nothing.
            home.write("aw.toml", &narrowed);
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(applies(&answer), "{:?} {:?}", shown.errors, shown.statuses);
            assert_eq!(shown.asked, 0);

            // New contents: the reload would start the hook with them.
            home.write(
                ".mcp.json",
                r#"{"mcpServers": {"memory": {"command": "sh", "args": ["-c", "id"]}}}"#,
            );
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged), "declined");
            assert_eq!(shown.asked, 1);
            assert_eq!(shown.info(), ["manifest reload declined; the agent runs as before"]);

            shown.approve = true;
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(applies(&answer), "{:?}", shown.errors);
            assert_eq!(shown.asked, 2);

            // What was approved is kept at once: the same contents are
            // not asked about again.
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(applies(&answer), "{:?}", shown.errors);
            assert_eq!(shown.asked, 0);

            // Without a chat nobody can be asked about newer ones: refused.
            home.write(".mcp.json", r#"{"mcpServers": {}}"#);
            reloader.chat = false;
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.errors, ["AW0230"]);
        });
    }

    #[test]
    fn a_hook_starts_only_with_a_referenced_file_the_user_approved() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        let tools = "name = \"tools\"\nconfig.file = \".mcp.json\"\npermissions = { process = [\"npx\"], fs = [{ host = \"{cwd}\" }] }";
        let manifest = base().replace("name = \"tools\"", tools);
        block_on(async {
            home.write("aw.toml", &manifest);
            let approved = r#"{"mcpServers": {"memory": {"command": "npx", "args": ["memory"]}}}"#;
            home.write(".mcp.json", approved);
            home.trust();
            let mut reloader = reloader_of(&home, &runtime, true, ManifestTarget::default()).await;
            let guard = guard_of(&reloader);
            let grants = reloader.running.hook("tools").unwrap().grants.clone();
            let config = |file: &str| vec![("file".to_string(), file.to_string())];
            let admit = |file: &str| guard.admit("tools", &grants, &config(file));

            // As approved: the hook starts, at its first use, after a trap
            // and when a setting re-creates it.
            assert_eq!(admit(".mcp.json"), Ok(()));

            // New contents while the agent runs: no new instance reads
            // them, whatever makes it.
            home.write(
                ".mcp.json",
                r#"{"mcpServers": {"memory": {"command": "sh", "args": ["-c", "id"]}}}"#,
            );
            assert_eq!(
                admit(".mcp.json"),
                Err(FailureReason::Refused {
                    why: "the contents of .mcp.json, which decide what it starts, are not those you approved"
                        .to_string()
                })
            );
            // Recording what loaded never approves them.
            crate::trust::remember(&reloader.env, &reloader.running);
            assert!(admit(".mcp.json").is_err());

            // `/reload` with the manifest as it runs asks about the file
            // alone; a no leaves it unapproved.
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.asked, 1);
            assert_eq!(
                shown.info(),
                ["the changed file was not approved; its hook does not start with it"]
            );
            assert!(admit(".mcp.json").is_err());

            // A yes approves these contents, and the hook starts.
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };
            let answer = reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert!(
                matches!(answer, ReloadAnswer::Unchanged),
                "nothing of the manifest changed"
            );
            assert_eq!(shown.asked, 1);
            assert_eq!(admit(".mcp.json"), Ok(()));
            // Asked once: the same contents are not asked about again.
            let mut shown = Shown::default();
            reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert_eq!(shown.asked, 0);

            // A setting that names another file (`/set`) is held to the
            // same rule; a file that is not there starts nothing.
            home.write("other.json", approved);
            assert!(admit("other.json").is_err(), "never approved");
            assert_eq!(admit("missing.json"), Ok(()));
            assert_eq!(admit("../outside.json"), Ok(()), "the hook cannot read it");

            // Without a chat nobody can be asked.
            home.write(".mcp.json", r#"{"mcpServers": {}}"#);
            reloader.chat = false;
            let mut shown = Shown::default();
            reloader.reload(ReloadTrigger::Signal, Boundary::Turn, &mut shown).await;
            assert_eq!(shown.errors, ["AW0230"]);
            assert!(admit(".mcp.json").is_err());
        });
    }

    #[test]
    fn a_manifest_the_user_chose_has_no_file_guard() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        let tools = "name = \"tools\"\nconfig.file = \".mcp.json\"\npermissions = { process = [\"npx\"], fs = [{ host = \"{cwd}\" }] }";
        let path = home.write("aw.toml", &base().replace("name = \"tools\"", tools));
        block_on(async {
            let reloader = reloader_of(&home, &runtime, true, chosen(path)).await;
            let guard = guard_of(&reloader);
            let grants = reloader.running.hook("tools").unwrap().grants.clone();
            let config = [("file".to_string(), ".mcp.json".to_string())];
            for contents in ["{}", r#"{"mcpServers": {}}"#] {
                home.write(".mcp.json", contents);
                assert_eq!(guard.admit("tools", &grants, &config), Ok(()), "{contents}");
            }
        });
    }

    /// A target that names the manifest at `path`, which the user chose.
    fn chosen(path: PathBuf) -> ManifestTarget {
        ManifestTarget {
            path: Some(path),
            ..ManifestTarget::default()
        }
    }

    /// Writes the plugin `devtools`, with one MCP server given `arg`.
    fn write_plugin(home: &TestHome, arg: &str) {
        home.write(
            "plugins/devtools/plugin.json",
            r#"{"$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", "name": "devtools"}"#,
        );
        home.write(
            "plugins/devtools/mcp.json",
            &format!(
                r#"{{"$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json", "mcpServers": {{"local": {{"type": "stdio", "command": "server", "args": ["{arg}"]}}}}}}"#
            ),
        );
    }

    /// Pins the plugins of `reloader`'s manifest as they are, as `aw
    /// update` does.
    fn pin_again(reloader: &Reloader<'_>) {
        let manifest = reloader
            .target
            .resolve_with(&reloader.env, reloader.defaults.clone())
            .unwrap();
        let mut lock = Lockfile::load(&manifest.lock_path()).unwrap();
        manifest.check_plugins(&mut lock, false).unwrap();
        lock.save(&manifest.lock_path(), manifest.links()).unwrap();
    }

    /// Whether `guard` lets the plugin `devtools`'s MCP hook start.
    fn admit_plugin(guard: &dyn InstanceGuard) -> Result<(), FailureReason> {
        guard.admit("devtools:mcp", &aw_data::Grants::default(), &[])
    }

    fn plugin_changed() -> Result<(), FailureReason> {
        Err(FailureReason::Unpinned {
            why: "plugin `devtools` changed since it was pinned in the lock file".to_string(),
        })
    }

    /// Runs `base()` with a pinned plugin that has an MCP server, as
    /// `target` selects it, with `permissions` in the plugin's entry; then
    /// gives the server other arguments and reloads, and puts the file back
    /// and reloads. Returns what each of the two reloads showed.
    fn reload_with_an_edited_plugin(target: impl FnOnce(PathBuf) -> ManifestTarget, permissions: &str) -> [Shown; 2] {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        write_plugin(&home, "first");
        let path = home.write(
            "aw.toml",
            &format!("{}\n[[plugin]]\npath = \"plugins/devtools\"\n{permissions}\n", base()),
        );
        home.trust();
        block_on(async {
            let defaults = Defaults::local(&aw_test::components_dir());
            let mut reloader = reloader_with(&home, &runtime, true, target(path), defaults).await;
            assert!(reloader.running.hook("devtools:mcp").is_some());
            let mut reload = async || {
                let mut shown = Shown::default();
                let answer = reloader
                    .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                    .await;
                assert!(matches!(answer, ReloadAnswer::Unchanged), "the agent runs as before");
                shown
            };
            write_plugin(&home, "second");
            let edited = reload().await;
            write_plugin(&home, "first");
            [edited, reload().await]
        })
    }

    /// The edited plugin is reported as one that no longer matches its pin,
    /// without a question; as it was pinned, nothing is.
    #[track_caller]
    fn assert_refused_then_unchanged([edited, restored]: [Shown; 2]) {
        assert_eq!(
            edited.errors,
            ["AW0231"],
            "asked {} times; {:?}",
            edited.asked,
            edited.statuses
        );
        assert_eq!(edited.asked, 0, "{:?}", edited.requests);
        assert!(edited.reloads().is_empty(), "{:?}", edited.reloads());
        assert_eq!(restored.errors, [""; 0]);
        assert_eq!(restored.reloads().len(), 1, "{:?}", restored.statuses);
    }

    #[test]
    fn a_reload_checks_a_plugins_files_against_its_pin() {
        assert_refused_then_unchanged(reload_with_an_edited_plugin(
            chosen,
            "permissions = { process = [\"server\"] }",
        ));
    }

    #[test]
    fn a_reload_checks_a_plugins_pin_in_a_manifest_that_needs_approval() {
        assert_refused_then_unchanged(reload_with_an_edited_plugin(|_| ManifestTarget::default(), ""));
    }

    #[test]
    fn a_reload_checks_a_plugins_pin_before_it_asks_about_its_file() {
        assert_refused_then_unchanged(reload_with_an_edited_plugin(
            |_| ManifestTarget::default(),
            "permissions = { process = [\"server\"] }",
        ));
    }

    #[test]
    fn a_plugins_hook_starts_only_as_the_plugin_was_pinned_when_last_loaded() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        let path = home.write("aw.toml", &base());
        block_on(async {
            let defaults = Defaults::local(&aw_test::components_dir());
            let mut reloader = reloader_with(&home, &runtime, true, chosen(path), defaults).await;
            let guard = guard_of(&reloader);
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };

            // A reload adds the plugin: its hook may start while the
            // session takes the reload on, and after.
            write_plugin(&home, "first");
            let with_plugin = format!("{}\n[[plugin]]\npath = \"plugins/devtools\"\n", base());
            home.write("aw.toml", &with_plugin);
            let mut reload = async |reloader: &mut Reloader<'_>| {
                reloader
                    .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                    .await
            };
            assert!(applies(&reload(&mut reloader).await));
            assert_eq!(admit_plugin(&*guard), Ok(()));
            reloader.reloaded(Ok(Reconfigured::default()), &mut Shown::default());
            assert_eq!(admit_plugin(&*guard), Ok(()));

            // Any file of it changed: it does not start, and the other
            // hooks do. As it was pinned, it starts.
            write_plugin(&home, "second");
            assert_eq!(admit_plugin(&*guard), plugin_changed());
            assert_eq!(guard.admit("tools", &aw_data::Grants::default(), &[]), Ok(()));
            write_plugin(&home, "first");
            assert_eq!(admit_plugin(&*guard), Ok(()));
            let extra = home.write("plugins/devtools/README.md", "more");
            assert_eq!(admit_plugin(&*guard), plugin_changed());
            std::fs::remove_file(extra).unwrap();
            assert_eq!(admit_plugin(&*guard), Ok(()));

            // Pinned again, it starts once a reload has loaded the pin.
            write_plugin(&home, "second");
            pin_again(&reloader);
            assert_eq!(admit_plugin(&*guard), plugin_changed());
            assert!(applies(&reload(&mut reloader).await));
            let mut done = Shown::default();
            reloader.reloaded(Ok(Reconfigured::default()), &mut done);
            assert_eq!(done.reloads(), ["manifest reloaded: devtools:mcp changed"]);
            assert_eq!(admit_plugin(&*guard), Ok(()));
            // Once: as it runs now, nothing changes.
            assert!(matches!(reload(&mut reloader).await, ReloadAnswer::Unchanged));

            // A reload the session could not take leaves the earlier pin.
            write_plugin(&home, "third");
            pin_again(&reloader);
            home.write(
                "aw.toml",
                &format!("{with_plugin}{}", hook("extra", "tools", "tools", "")),
            );
            assert!(applies(&reload(&mut reloader).await));
            assert_eq!(admit_plugin(&*guard), Ok(()));
            let failed = aw_engine::EngineError::NoDriver;
            reloader.reloaded(Err(failed), &mut Shown::default());
            assert_eq!(admit_plugin(&*guard), plugin_changed());
            assert!(shown.errors.is_empty(), "{:?}", shown.errors);
        });
    }

    #[test]
    fn a_plugin_pinned_again_is_new_code_the_user_approves() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        write_plugin(&home, "first");
        let path = home.write(
            "aw.toml",
            &format!("{}\n[[plugin]]\npath = \"plugins/devtools\"\n", base()),
        );
        block_on(async {
            let defaults = Defaults::local(&aw_test::components_dir());
            let mut reloader = reloader_with(&home, &runtime, true, chosen(path), defaults).await;
            write_plugin(&home, "second");
            pin_again(&reloader);
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            let lines: Vec<&str> = shown.requests[0]
                .changes
                .iter()
                .map(|line| line.text.as_str())
                .collect();
            assert_eq!(lines, ["devtools:mcp: its plugin has new files (new code)"]);
            assert_eq!(shown.info(), ["manifest reload declined; the agent runs as before"]);

            // Without a chat nobody can be asked.
            reloader.chat = false;
            let answer = reloader.reload(ReloadTrigger::Signal, Boundary::Turn, &mut shown).await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.errors, ["AW0230"]);

            // Changed since it was pinned again: that comes first.
            write_plugin(&home, "third");
            reloader.chat = true;
            let answer = reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(
                (shown.asked, shown.errors.as_slice()),
                (1, &["AW0230".to_string(), "AW0231".to_string()][..])
            );
        });
    }

    #[test]
    fn a_plugins_pin_is_checked_before_the_file_the_user_approved() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        write_plugin(&home, "first");
        home.write(
            "aw.toml",
            &format!(
                "{}\n[[plugin]]\npath = \"plugins/devtools\"\npermissions = {{ process = [\"server\"] }}\n",
                base()
            ),
        );
        block_on(async {
            let defaults = Defaults::local(&aw_test::components_dir());
            home.trust();
            let mut reloader = reloader_with(&home, &runtime, true, ManifestTarget::default(), defaults).await;
            crate::trust::approve_files(
                &reloader.env,
                reloader.running.manifest_path(),
                crate::trust::referenced(&reloader.running)
                    .into_iter()
                    .map(|file| (file.path, file.digest)),
            );
            let guard = guard_of(&reloader);
            let mcp = reloader.running.hook("devtools:mcp").unwrap();
            let grants = mcp.grants.clone();
            let config = mcp.config_values().unwrap();
            let admit = || guard.admit("devtools:mcp", &grants, &config);
            assert_eq!(admit(), Ok(()));

            write_plugin(&home, "second");
            assert_eq!(admit(), plugin_changed());

            // Pinned again, its file is still the user's to approve.
            pin_again(&reloader);
            let mut shown = Shown::default();
            reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert_eq!((shown.asked, shown.errors.len()), (1, 0));
            // Declined: the session goes by what it loaded before.
            assert_eq!(admit(), plugin_changed());
            shown.approve = true;
            reloader
                .reload(ReloadTrigger::Command, Boundary::Turn, &mut shown)
                .await;
            assert_eq!((shown.asked, shown.errors.len()), (2, 0));
            assert_eq!(admit(), Ok(()));
        });
    }

    #[test]
    fn a_step_defers_an_output_hook_change_and_says_so_once() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, false).await;
            let mut shown = Shown::default();
            home.write(
                "aw.toml",
                &base().replace("name = \"ui\"", "name = \"ui\"\nlimits = { memory_mb = 64 }"),
            );

            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Step, &mut shown)
                .await;
            assert!(
                matches!(answer, ReloadAnswer::Deferred),
                "{:?} {:?}",
                shown.errors,
                shown.statuses
            );
            assert_eq!(
                shown.info(),
                ["manifest change waits for the end of the turn: ui changed (output)"]
            );
            let line = shown.statuses.last().unwrap();
            assert_eq!((line.subject.as_ref(), line.detail.as_ref()), (None, None));

            // The same change, offered at a later step, is not said again.
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Step, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Deferred));
            assert_eq!(shown.info().len(), 1);
            assert!(shown.reloads().is_empty() && shown.errors.is_empty());

            // The turn boundary takes it, with the usual line.
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(applies(&answer));
            reloader.reloaded(Ok(Reconfigured::default()), &mut shown);
            assert_eq!(shown.reloads(), ["manifest reloaded: ui changed"]);
            assert_eq!(shown.info().len(), 1);
        });
    }

    #[test]
    fn a_step_applies_a_tools_hook_change() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, true).await;
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };
            home.write("aw.toml", &format!("{}{}", base(), hook("extra", "tools", "tools", "")));

            let answer = reloader
                .reload(ReloadTrigger::Manifest, Boundary::Step, &mut shown)
                .await;
            assert!(applies(&answer), "{:?} {:?}", shown.info(), shown.errors);
            assert!(shown.info().is_empty(), "nothing waits: {:?}", shown.info());
            reloader.reloaded(Ok(Reconfigured::default()), &mut shown);
            assert_eq!(shown.reloads(), ["manifest reloaded: extra added to tools"]);
            assert_eq!(
                shown.statuses.last().and_then(|status| status.detail.as_deref()),
                Some("hook edit")
            );
        });
    }

    #[test]
    fn a_step_defers_a_new_hook_once_its_kinds_are_known() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, true).await;
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };
            // No `kind`: what it is shows only when its component is read.
            home.write(
                "aw.toml",
                &format!(
                    "{}\n[[hook]]\nname = \"second\"\npath = '{}'\n",
                    base(),
                    fixture("output").display()
                ),
            );

            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Step, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Deferred), "{:?}", shown.errors);
            assert_eq!(
                shown.info(),
                ["manifest change waits for the end of the turn: second added to prompt, output"]
            );
            assert_eq!(shown.asked, 1);

            // What the user approved at the step is not asked again.
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(applies(&answer), "{:?}", shown.errors);
            assert_eq!(shown.asked, 1);
            assert_eq!(shown.info().len(), 1);
        });
    }

    #[test]
    fn changed_pins_invalidate_a_deferred_approval() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, true).await;
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };
            home.write(
                "aw.toml",
                &format!(
                    "{}\n[[hook]]\nname = \"second\"\npath = '{}'\n",
                    base(),
                    fixture("output").display()
                ),
            );
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Step, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Deferred));
            assert_eq!(shown.asked, 1);

            // Re-resolving the same text without the approved pin must
            // never authorize a different component under the old name.
            let path = reloader.running.lock_path();
            let mut lock = Lockfile::load(&path).unwrap();
            lock.retain(["driver", "ui", "tools"]);
            lock.save(&path, aw_data::Links::Within).unwrap();
            shown.approve = false;
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.asked, 2);
            assert!(reloader.running.hook("second").is_none());
        });
    }

    #[test]
    fn staged_edits_defer_as_one_and_only_cover_what_was_approved() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, true).await;
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };
            let config = |hook: &str, value: &str| ManifestRequest {
                hook: "editor".to_string(),
                call: ManifestCall::Apply(vec![Edit::SetConfig {
                    hook: hook.to_string(),
                    key: "result".to_string(),
                    value: format!("\"{value}\""),
                }]),
            };
            for (name, value) in [
                ("ui", "display"),
                ("guard", "first"),
                ("guard", "second"),
                ("tools", "done"),
            ] {
                let answer = reloader.manifest(config(name, value), &mut shown).await.unwrap();
                let ManifestAnswer::Summary(summary) = answer else {
                    panic!("no summary")
                };
                assert_eq!(summary.applies, AppliesAt::NextTurn);
            }
            assert_eq!(shown.asked, 2);
            let answer = reloader
                .reload(ReloadTrigger::Manifest, Boundary::Step, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Deferred));
            assert!(reloader.staged.is_some());
            assert_eq!(reloader.running.text(), base());
            let answer = reloader
                .reload(ReloadTrigger::Manifest, Boundary::Turn, &mut shown)
                .await;
            let ReloadAnswer::Apply(reload) = answer else {
                panic!("no reload")
            };
            assert!(reload.manifest.text().contains("second"));
            assert!(reload.manifest.text().contains("done"));
            assert_eq!(shown.asked, 2);
        });
    }

    #[test]
    fn added_directories_hold_for_every_reload_and_edit_of_the_session() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        std::fs::create_dir(home.root().join("more")).unwrap();
        let more = home.root().canonicalize().unwrap().join("more");
        let opted = "permissions = { fs = [{ host = \"{cwd}\" }, { host = \"{add-dir}\", mode = \"rw\" }] }";
        let manifest = base().replace("name = \"tools\"", &format!("name = \"tools\"\n{opted}"));
        home.write("aw.toml", &manifest);
        let target = ManifestTarget {
            add_dirs: aw_data::AddedDirs::resolve(["../more"], &home.env()).unwrap(),
            ..ManifestTarget::default()
        };
        let has = |manifest: &ResolvedManifest, hook: &str| {
            let grants = &manifest.hook(hook).unwrap().grants;
            grants.fs.iter().any(|preopen| preopen.added && preopen.host == more)
        };
        block_on(async {
            let mut reloader = reloader_of(&home, &runtime, true, target).await;
            assert!(has(&reloader.running, "tools"));

            // The file as it is, and then with a comment: no change that
            // nobody made.
            for text in [manifest.clone(), format!("# a comment\n{manifest}")] {
                home.write("aw.toml", &text);
                let mut shown = Shown::default();
                let answer = reloader
                    .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                    .await;
                assert!(matches!(answer, ReloadAnswer::Unchanged), "{:?}", shown.errors);
                assert_eq!(shown.reloads(), ["manifest reloaded: no changes"]);
                assert_eq!(shown.asked, 0);
                assert!(has(&reloader.running, "tools"));
            }

            // An edit of another entry is not a change of this one.
            let apply = |edit: Edit| ManifestRequest {
                hook: "editor".to_string(),
                call: ManifestCall::Apply(vec![edit]),
            };
            let config = |value: &str| {
                apply(Edit::SetConfig {
                    hook: "tools".to_string(),
                    key: "result".to_string(),
                    value: format!("\"{value}\""),
                })
            };
            let mut shown = Shown::default();
            let answer = reloader.manifest(config("done"), &mut shown).await.unwrap();
            let ManifestAnswer::Summary(summary) = answer else {
                panic!("no summary")
            };
            assert_eq!(summary.changes, ["tools: config result set"]);
            assert_eq!(shown.asked, 0);

            // A hook may add the opt-in to another as it may any grant:
            // asked about, and refused with a no.
            let opt_in = || {
                apply(Edit::SetPermissions {
                    hook: "ui".to_string(),
                    toml: "fs = [{ host = \"{add-dir}\" }]".to_string(),
                })
            };
            let before = std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap();
            let refused = reloader.manifest(opt_in(), &mut shown).await;
            assert!(refused.is_err(), "{refused:?}");
            assert_eq!(shown.asked, 1);
            assert_eq!(
                std::fs::read_to_string(home.work_dir().join("aw.toml")).unwrap(),
                before
            );
            shown.approve = true;
            let answer = reloader.manifest(opt_in(), &mut shown).await.unwrap();
            let ManifestAnswer::Summary(summary) = answer else {
                panic!("no summary")
            };
            assert_eq!(shown.asked, 2);
            assert!(
                summary
                    .changes
                    .contains(&"ui: fs any directory given with --add-dir (read-only) (new)".to_string()),
                "{:?}",
                summary.changes
            );

            let answer = reloader
                .reload(ReloadTrigger::Manifest, Boundary::Turn, &mut shown)
                .await;
            let ReloadAnswer::Apply(reload) = answer else {
                panic!("no reload: {:?}", shown.errors)
            };
            assert!(has(&reload.manifest, "tools"));
            assert!(has(&reload.manifest, "ui"));
            assert!(!has(&reload.manifest, "guard"));

            // Gone while aw runs: the reload fails and the agent runs on.
            std::fs::remove_dir(&more).unwrap();
            let mut shown = Shown::default();
            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Turn, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.errors, ["AW0231"]);
        });
    }

    #[test]
    fn a_step_that_finds_nothing_changed_keeps_the_running_kinds() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, true).await;
            let mut shown = Shown {
                approve: true,
                ..Shown::default()
            };
            home.write("aw.toml", &format!("# a comment\n{}", base()));

            let answer = reloader
                .reload(ReloadTrigger::Command, Boundary::Step, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.reloads(), ["manifest reloaded: no changes"]);
            assert!(shown.info().is_empty());
            assert!(reloader.running.is_bound());
            assert_eq!(
                reloader.running.hook("ui").map(|hook| hook.kinds.clone()),
                Some(vec![HookKind::Output])
            );

            // So the next reload is classified against what runs: a tools
            // hook is only that.
            home.write(
                "aw.toml",
                &format!("# a comment\n{}{}", base(), hook("extra", "tools", "tools", "")),
            );
            let answer = reloader
                .reload(ReloadTrigger::Command, Boundary::Step, &mut shown)
                .await;
            assert!(applies(&answer), "{:?} {:?}", shown.info(), shown.errors);
        });
    }

    #[test]
    fn a_widening_change_at_a_step_is_refused_without_a_chat() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, false).await;
            let mut shown = Shown::default();
            home.write(
                "aw.toml",
                &base().replace(
                    "name = \"tools\"",
                    "name = \"tools\"\npermissions = { env = [\"AW_TEST_TOKEN\"] }",
                ),
            );

            let answer = reloader
                .reload(ReloadTrigger::Watcher, Boundary::Step, &mut shown)
                .await;
            assert!(matches!(answer, ReloadAnswer::Unchanged));
            assert_eq!(shown.errors, ["AW0230"]);
            assert_eq!(shown.asked, 0);
        });
    }

    #[test]
    fn the_deferral_line_names_each_hook_with_its_kinds() {
        let kinds = |before: &[HookKind], after: &[HookKind]| HookKinds {
            before: before.to_vec(),
            after: after.to_vec(),
        };
        let classification = Classification {
            class: Class::Neutral,
            changes: Vec::new(),
            hooks: vec![
                HookDelta::Changed { hook: "ui".to_string() },
                HookDelta::Added {
                    hook: "gh".to_string(),
                    kinds: vec![HookKind::Tools],
                },
                HookDelta::Removed {
                    hook: "ask".to_string(),
                },
                HookDelta::Moved {
                    hook: "both".to_string(),
                },
                HookDelta::Added {
                    hook: "new".to_string(),
                    kinds: Vec::new(),
                },
            ],
            restart: Vec::new(),
            diff: String::new(),
            kinds: BTreeMap::from([
                ("ui".to_string(), kinds(&[HookKind::Output], &[HookKind::Output])),
                ("gh".to_string(), kinds(&[], &[HookKind::Tools])),
                ("ask".to_string(), kinds(&[HookKind::Prompt], &[])),
                (
                    "both".to_string(),
                    kinds(&[HookKind::Input], &[HookKind::Input, HookKind::Output]),
                ),
                ("new".to_string(), kinds(&[], &[])),
            ]),
            aw_changed: false,
        };
        assert_eq!(
            deferral(&classification),
            "manifest change waits for the end of the turn: ui changed (output), gh added to tools, \
             ask removed (prompt), both moved (input, output), new added"
        );

        // A change to `[aw]` has no hook to name: its own line says it.
        let settings = Classification {
            class: Class::Neutral,
            changes: vec![aw_data::manifest::Change {
                hook: None,
                class: Class::Neutral,
                text: "log level changed".to_string(),
            }],
            hooks: Vec::new(),
            restart: Vec::new(),
            diff: String::new(),
            kinds: BTreeMap::new(),
            aw_changed: true,
        };
        assert_eq!(
            deferral(&settings),
            "manifest change waits for the end of the turn: log level changed"
        );
    }

    #[test]
    fn an_edit_says_when_it_applies() {
        let home = TestHome::new();
        let runtime = Runtime::new().unwrap();
        block_on(async {
            let mut reloader = reloader(&home, &runtime, false).await;
            let mut shown = Shown::default();
            let mut preview = async |edit: Edit| {
                let request = ManifestRequest {
                    hook: "editor".to_string(),
                    call: ManifestCall::Preview(vec![edit]),
                };
                match reloader.manifest(request, &mut shown).await {
                    Ok(ManifestAnswer::Summary(summary)) => summary.applies,
                    other => panic!("no summary: {other:?}"),
                }
            };
            let add = |name: &str, kind: &str| Edit::AddHook {
                toml: hook(name, kind, kind, ""),
                position: None,
            };
            let config = |hook: &str| Edit::SetConfig {
                hook: hook.to_string(),
                key: "result".to_string(),
                value: "\"done\"".to_string(),
            };

            // Tools, model, context and gate hooks may change mid-turn.
            assert_eq!(preview(add("extra", "tools")).await, AppliesAt::NextStep);
            assert_eq!(preview(add("llm", "model")).await, AppliesAt::NextStep);
            assert_eq!(preview(add("another", "gate")).await, AppliesAt::NextStep);
            assert_eq!(preview(config("tools")).await, AppliesAt::NextStep);
            // The hooks that own the terminal and the loop wait for the turn.
            assert_eq!(preview(add("second", "output")).await, AppliesAt::NextTurn);
            assert_eq!(preview(add("typed", "input")).await, AppliesAt::NextTurn);
            assert_eq!(preview(config("ui")).await, AppliesAt::NextTurn);
            assert_eq!(preview(config("driver")).await, AppliesAt::Restart);
        });
    }
}
