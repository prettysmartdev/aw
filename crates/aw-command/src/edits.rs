//! Edits a hook makes to the running agent's manifest through
//! `aw:host/manifest`, and how they become a reload.
//!
//! Every batch takes the steps any reload does, before anything is
//! written: the edits are made to the file's text (`aw_data::manifest::edit`,
//! comments and order kept), the result is resolved like a saved file,
//! classified against the running manifest, approved by the user when it
//! widens (refused without a chat), and its new components fetched and
//! pinned. Only then are the file and its lock written, under the file's
//! edit lock and only over the file the session runs, with a numbered
//! backup. The reload waits for an eligible boundary, where the watcher and
//! the reload see the same file and ask nothing again. A failure at any
//! step changes nothing, and a staged edit whose reload cannot apply is
//! undone.
//!
//! In fork mode (`aw --fork`) the first batch is written to a fork made for
//! it instead ([`crate::fork`]), and the later ones to that fork.

use std::collections::BTreeSet;
use std::path::PathBuf;

use aw_data::manifest::{Classification, Edit, Edited, ManifestHistory, ManifestLock, classify, edit, rebase_paths};
use aw_data::{Digest, FileAction, HookOrigin, Lockfile, ResolvedManifest, SourceFile};
use aw_engine::{
    AppliesAt, EditSummary, ManifestAnswer, ManifestCall, ManifestRefusal, ManifestRequest, ReloadTrigger,
};

use crate::error::AwError;
use crate::fork::{Batch, EditsTo};
use crate::frontend::Notice;
use crate::reload::{Ask, Reloader, Staged, Staging};
use crate::run::RunFrontend;
use crate::target::ResolveInputs;

/// Why an edit changed nothing, with the error that says so.
#[derive(Debug)]
enum Refused {
    Denied(AwError),
    Invalid(AwError),
    Conflict(AwError),
    NeedsApproval(AwError),
    Declined,
    Failed(AwError),
}

impl Refused {
    /// The error the user is shown as well as the hook, if any: what is
    /// not the model's own mistake.
    fn into_notice(self) -> Option<AwError> {
        match self {
            Refused::Denied(error)
            | Refused::Conflict(error)
            | Refused::NeedsApproval(error)
            | Refused::Failed(error) => Some(error),
            Refused::Invalid(_) | Refused::Declined => None,
        }
    }

    fn refusal(&self, env: &aw_data::ProcessEnv) -> ManifestRefusal {
        match self {
            Refused::Denied(error) => ManifestRefusal::Denied(worded(error, env)),
            Refused::Invalid(error) => ManifestRefusal::Invalid(worded(error, env)),
            Refused::Conflict(error) => ManifestRefusal::Conflict(worded(error, env)),
            Refused::NeedsApproval(error) => ManifestRefusal::NeedsApproval(format!(
                "{}\nto make this change without a chat, edit the manifest file yourself and restart aw",
                worded(error, env)
            )),
            Refused::Declined => ManifestRefusal::Declined,
            Refused::Failed(error) => ManifestRefusal::Failed(worded(error, env)),
        }
    }
}

/// `error` as a hook is told it: its code and message, where it points,
/// and its fix, as aw shows errors (`cli.md`).
fn worded(error: &AwError, env: &aw_data::ProcessEnv) -> String {
    let report = error.report(env);
    let mut text = format!("error[{}]: {}", report.code, report.message);
    if let Some(location) = &report.location {
        text.push_str(&format!(
            "\n  --> {}:{}:{}",
            location.path, location.line, location.column
        ));
        for (number, line) in &location.excerpt {
            text.push_str(&format!("\n{number:>4} | {line}"));
        }
    }
    if let Some(help) = &report.help {
        text.push_str(&format!("\nhelp: {help}"));
    }
    text
}

/// What a batch does to the file.
enum Change {
    /// These edits, applied to the file.
    Edits(Vec<Edit>),
    /// The file restored from its last backup.
    Undo,
}

impl Reloader<'_> {
    /// Answers a hook's call through `aw:host/manifest`.
    pub(crate) async fn manifest(
        &mut self,
        request: ManifestRequest,
        frontend: &mut dyn RunFrontend,
    ) -> Result<ManifestAnswer, ManifestRefusal> {
        let ManifestRequest { hook, call } = request;
        let result = match call {
            ManifestCall::Current => self.current().map(ManifestAnswer::Current),
            ManifestCall::Preview(edits) => self.preview(&hook, &edits).map(ManifestAnswer::Summary),
            ManifestCall::Apply(edits) => self
                .apply(&hook, Change::Edits(edits), frontend)
                .await
                .map(ManifestAnswer::Summary),
            ManifestCall::Undo => self
                .apply(&hook, Change::Undo, frontend)
                .await
                .map(ManifestAnswer::Summary),
            ManifestCall::Available => Ok(ManifestAnswer::Available(
                aw_data::Components::from_env(&self.env).available(),
            )),
        };
        result.map_err(|refused| {
            let refusal = refused.refusal(&self.env);
            if let Some(error) = refused.into_notice() {
                frontend.notice(Notice::Error(error));
            }
            refusal
        })
    }

    fn path(&self) -> PathBuf {
        self.running.manifest_path().to_path_buf()
    }

    /// The file the next edit starts from: as the last edit wrote it, else
    /// as the session loaded it.
    fn base(&self) -> String {
        match &self.staged {
            Some(staged) => staged.text.clone(),
            None => self.running.text().to_string(),
        }
    }

    /// Refuses when the file on disk is not `base`.
    fn check_unchanged(&self, base: &str) -> Result<(), Refused> {
        let path = self.path();
        let text = std::fs::read_to_string(&path).map_err(|source| {
            Refused::Failed(AwError::Io {
                action: FileAction::Read,
                path: path.clone(),
                source,
            })
        })?;
        if text != base {
            return Err(Refused::Conflict(AwError::ManifestConflict { path, held: false }));
        }
        Ok(())
    }

    /// The manifest the last edit made, else the running one: what the
    /// next batch is classified against, each hook's kinds known.
    fn staged_manifest(&self) -> &ResolvedManifest {
        self.staged.as_ref().map_or(&self.running, |staged| &staged.manifest)
    }

    /// The hooks the layers below the file have.
    fn below(&self) -> Vec<String> {
        self.defaults.hooks().iter().map(|hook| hook.name.clone()).collect()
    }

    /// `edits` made to `base`, the manifest file's text. In a fork, a
    /// relative path an edit writes means what it means without one: it
    /// resolves against the directory the session's manifest started in,
    /// and is written out.
    fn edited(&self, base: &str, edits: &[Edit]) -> Result<Edited, Refused> {
        let path = self.path();
        let make = |base: &str| {
            edit(&SourceFile::new(&path, base), edits, &self.below()).map_err(|error| Refused::Invalid(error.into()))
        };
        let (Some(origin), Some(dir)) = (&self.target.directory, path.parent()) else {
            return make(base);
        };
        let failed = |source| Refused::Failed(AwError::io(FileAction::Write, &path)(source));
        // A relative path the user wrote in the fork is the fork's own.
        let mut edited = make(&rebase_paths(base, dir).map_err(failed)?)?;
        edited.text = rebase_paths(&edited.text, origin).map_err(failed)?;
        Ok(edited)
    }

    /// `text` resolved as the manifest file, pinned by the lock on disk.
    fn resolve(&self, text: String) -> Result<(ResolvedManifest, Lockfile), Refused> {
        let mut manifest = self
            .target
            .resolve_from(&self.env, ResolveInputs::new(self.defaults.clone()).text(text))
            .map_err(Refused::Invalid)?;
        let lock = Lockfile::load(&manifest.lock_path()).map_err(|error| Refused::Failed(error.into()))?;
        manifest.pin(&lock);
        Ok((manifest, lock))
    }

    /// Checks the config of each hook of `manifest` whose component's keys
    /// are known without fetching anything, at every depth and with its
    /// secret references: aw's own components, as this release copied
    /// them, and any component already on disk or in the cache under its
    /// pin in `lock`. Even without a declaration, malformed references
    /// are checked. So an edit that hook could not
    /// start with is refused before the user is asked to approve it. Every
    /// other hook is checked once its component is fetched, before anything
    /// is written ([`config_refusal`]).
    fn check_known_config(&self, manifest: &ResolvedManifest, lock: &Lockfile) -> Result<(), Refused> {
        let components = aw_data::Components::from_env(&self.env);
        let mut cached = None;
        for hook in manifest.hooks() {
            let declared = match components.declared_config(&hook.source) {
                Some(declared) => Some(declared),
                None => cached
                    .get_or_insert_with(|| aw_engine::cached_metadata(manifest, lock))
                    .remove(&hook.name),
            };
            if let Some(declared) = declared {
                aw_data::check_config(hook, &declared).map_err(|error| Refused::Invalid(error.into()))?;
            }
        }
        Ok(())
    }

    /// The manifest file as written, then the hooks of the layers below,
    /// as comments.
    fn current(&self) -> Result<String, Refused> {
        let path = self.path();
        let mut text = std::fs::read_to_string(&path).map_err(|source| {
            Refused::Failed(AwError::Io {
                action: FileAction::Read,
                path: path.clone(),
                source,
            })
        })?;
        let below: Vec<String> = self
            .running
            .hooks()
            .iter()
            .filter(|hook| hook.origin == HookOrigin::Default)
            .map(|hook| {
                let kinds = hook.kinds_text();
                let kinds = if kinds.is_empty() {
                    String::new()
                } else {
                    format!(" ({kinds})")
                };
                format!("#   {}{kinds}, from {}\n", hook.name, hook.source)
            })
            .collect();
        if !below.is_empty() {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(
                "\n# Below this file, from aw's defaults (change one with an entry of the same\n# name and `replace = true`, or remove it with `[aw] remove`):\n",
            );
            text.extend(below);
        }
        Ok(text)
    }

    /// What `edits` would change, changing nothing.
    fn preview(&self, hook: &str, edits: &[Edit]) -> Result<EditSummary, Refused> {
        let base = self.base();
        self.check_unchanged(&base)?;
        let edited = self.edited(&base, edits)?;
        let (after, lock) = self.resolve(edited.text)?;
        self.check_known_config(&after, &lock)?;
        let before = self.staged_manifest();
        self.check_targets(hook, before, &after, &edited.targets)?;
        let batch = classify(before, &after);
        let reload = classify(&self.running, &after);
        Ok(summary(&batch, &reload))
    }

    /// Refuses edits to `hook`'s own entry and to any entry that holds the
    /// `manifest` grant, before or after: named by an edit, or changed in
    /// any way by the batch.
    fn check_targets(
        &self,
        hook: &str,
        before: &ResolvedManifest,
        after: &ResolvedManifest,
        targets: &[String],
    ) -> Result<(), Refused> {
        let holds = |name: &str| {
            before.hook(name).is_some_and(|hook| hook.grants.manifest)
                || after.hook(name).is_some_and(|hook| hook.grants.manifest)
        };
        let denied = |target: &str, reason: &'static str| {
            Refused::Denied(AwError::ManifestEditDenied {
                hook: hook.to_string(),
                target: target.to_string(),
                reason,
            })
        };
        for target in targets {
            if target == hook {
                return Err(denied(target, "it is the hook's own entry"));
            }
            if holds(target) {
                return Err(denied(target, "it holds the manifest grant"));
            }
        }
        // However the batch was written, an entry that holds the grant
        // comes out as it went in.
        let names: BTreeSet<&str> = before
            .hooks()
            .iter()
            .chain(after.hooks())
            .map(|hook| hook.name.as_str())
            .filter(|name| *name == hook || holds(name))
            .collect();
        for name in names {
            let same = match (before.hook(name), after.hook(name)) {
                (Some(was), Some(now)) => {
                    was.source == now.source
                        && was.sha256 == now.sha256
                        && was.config == now.config
                        && was.grants == now.grants
                        && was.limits == now.limits
                        && was.stack == now.stack
                        && was.uses == now.uses
                        && was.declared_kinds == now.declared_kinds
                        && was.settings == now.settings
                }
                _ => false,
            };
            if !same {
                let reason = if name == hook {
                    "it is the hook's own entry"
                } else {
                    "it holds the manifest grant"
                };
                return Err(denied(name, reason));
            }
        }
        Ok(())
    }

    /// Applies `change`: classify, approve if widening, fetch and pin,
    /// write the file and its lock, then queue the reload.
    async fn apply(
        &mut self,
        hook: &str,
        change: Change,
        frontend: &mut dyn RunFrontend,
    ) -> Result<EditSummary, Refused> {
        let path = self.path();
        // Before its first edit, a session in fork mode has no history: the
        // file's belongs to the file, which it does not write.
        let forking = self.edits_to == EditsTo::NewFork;
        if forking && matches!(change, Change::Undo) {
            return Err(Refused::Failed(AwError::NothingToUndo { path }));
        }
        let held = || {
            Refused::Conflict(AwError::ManifestConflict {
                path: path.clone(),
                held: true,
            })
        };
        // Only read, the file may be edited or forked by another session
        // meanwhile; what is written then is the fork, under its own lock.
        let _lock = if forking {
            None
        } else {
            let lock = ManifestLock::try_acquire(&path)
                .map_err(|source| Refused::Failed(AwError::io(FileAction::Lock, &path)(source)))?;
            Some(lock.ok_or_else(held)?)
        };
        let base = self.base();
        self.check_unchanged(&base)?;
        let history = ManifestHistory::new(self.running.paths().state_dir(), &path);
        let history_failed = |source| {
            Refused::Failed(AwError::Io {
                action: FileAction::Write,
                path: history.dir().to_path_buf(),
                source,
            })
        };
        let (text, targets, undone, title) = match change {
            Change::Edits(edits) => {
                let edited = self.edited(&base, &edits)?;
                let title =
                    format!("Hook `{hook}` asks to change the manifest. These changes widen what the agent can do:");
                (edited.text, edited.targets, None, title)
            }
            Change::Undo => {
                let backup = history
                    .last()
                    .map_err(history_failed)?
                    .ok_or_else(|| Refused::Failed(AwError::NothingToUndo { path: path.clone() }))?;
                if backup.wrote != Some(Digest::of(base.as_bytes())) {
                    return Err(Refused::Conflict(AwError::ManifestConflict {
                        path: path.clone(),
                        held: false,
                    }));
                }
                let title = "Undoing the last manifest edit widens what the agent can do:".to_string();
                (backup.text, Vec::new(), Some(backup.number), title)
            }
        };
        let (after, mut lock) = self.resolve(text.clone())?;
        self.check_targets(hook, self.staged_manifest(), &after, &targets)?;
        self.check_known_config(&after, &lock)?;
        if text == base {
            return Ok(summary(
                &classify(self.staged_manifest(), &after),
                &classify(&self.running, &after),
            ));
        }

        // Approve and fetch against what runs, as at the turn boundary.
        let mut approved = self
            .staged
            .as_ref()
            .filter(|staged| {
                // Two different changes can have the same description,
                // for example successive edits to a gate's config.
                staged.lock == lock
                    && staged.manifest.plugins() == after.plugins()
                    && !classify(&staged.manifest, &after).is_widening()
            })
            .map(|staged| staged.approved.clone())
            .unwrap_or_default();
        let ask = Ask {
            title,
            declined: "manifest edit declined; nothing changed",
        };
        let lock_before = std::fs::read(after.lock_path()).ok();
        let pins = lock.clone();
        let (lock_changed, after) = match self.stage(after, &mut lock, &mut approved, ask, frontend).await {
            // It runs as the running manifest does, whose hooks' kinds are
            // known.
            Ok(Staging::Unchanged(manifest)) => (false, self.unchanged(*manifest)),
            Ok(Staging::Ready(reload, _)) => (reload.prepared.lock_changed(), reload.manifest),
            Ok(Staging::Declined) => return Err(Refused::Declined),
            Err(error @ AwError::ReloadRefused { .. }) => return Err(Refused::NeedsApproval(error)),
            Err(error) if config_refusal(&error) => return Err(Refused::Invalid(error)),
            Err(error) => return Err(Refused::Failed(AwError::ReloadFailed { cause: Box::new(error) })),
        };

        // The batch, as it changes what the last edit made.
        let changes = classify(self.staged_manifest(), &after);
        let reload = classify(&self.running, &after);

        // Nothing is written over a file someone changed meanwhile.
        self.check_unchanged(&base)?;
        let mut batch = Batch {
            path: path.clone(),
            base,
            text,
            lock,
            lock_before,
            lock_changed,
            approved,
            manifest: after,
        };
        let fork = match forking {
            true => Some(self.fork(&pins, &mut batch).map_err(Refused::Failed)?),
            false => None,
        };
        let backup = self.write(&batch, undone).map_err(Refused::Failed)?;
        if let Some(fork) = fork {
            self.move_to(fork, frontend);
        }
        let written_lock = if batch.lock_changed {
            Some(batch.lock.to_toml().into_bytes())
        } else {
            batch.lock_before.clone()
        };
        self.writes.record(&batch.text, written_lock);
        let staged = self.staged.take();
        let mut backups = staged.as_ref().map(|staged| staged.backups.clone()).unwrap_or_default();
        backups.extend(backup);
        if let Some(number) = undone {
            backups.retain(|known| *known != number);
        }
        self.staged = Some(Staged {
            text: batch.text,
            lock: batch.lock,
            approved: batch.approved,
            before: staged.map_or_else(|| (batch.base, batch.lock_before), |staged| staged.before),
            backups,
            manifest: batch.manifest,
        });
        self.boundary.reload(ReloadTrigger::Manifest);
        Ok(summary(&changes, &reload))
    }

    /// Writes `batch` to the manifest file and its lock, after a backup of
    /// the file, whose number it returns; an undo drops the backup `undone`
    /// it restores instead. A failure leaves both files as they were.
    fn write(&self, batch: &Batch, undone: Option<u64>) -> Result<Option<u64>, AwError> {
        let Batch { path, base, text, .. } = batch;
        let history = ManifestHistory::new(self.running.paths().state_dir(), path);
        let backup = match undone {
            None => {
                let saved = history.save(base, text);
                Some(saved.map_err(AwError::io(FileAction::Write, history.dir()))?)
            }
            Some(_) => None,
        };
        let links = batch.manifest.links();
        let written = aw_data::rewrite_atomic(path, text.as_bytes(), links)
            .map_err(AwError::io(FileAction::Write, path))
            .and_then(|()| match batch.lock_changed {
                true => batch.lock.save(&aw_data::lock_path(path), links).map_err(AwError::from),
                false => Ok(()),
            });
        if let Err(error) = written {
            let _ = aw_data::rewrite_atomic(path, base.as_bytes(), links);
            if let Some(number) = backup {
                let _ = history.remove(number);
            }
            return Err(error);
        }
        if let Some(number) = undone {
            let _ = history.remove(number);
        }
        Ok(backup)
    }
}

/// Whether `error`, from staging an edit once its components are fetched,
/// is a config its hook's component cannot read: the model's own mistake,
/// which it is told and the user is not.
fn config_refusal(error: &AwError) -> bool {
    use aw_data::ManifestError;
    matches!(
        error,
        AwError::Manifest(
            ManifestError::InvalidConfig { .. }
                | ManifestError::InvalidSecretFormat { .. }
                | ManifestError::MissingSecret { .. }
        )
    )
}

/// What `batch` changes, and when the `reload` it is part of applies:
/// every edit not yet running reloads at once, so the batch takes effect
/// when all of them, against what runs, may.
fn summary(classification: &Classification, reload: &Classification) -> EditSummary {
    EditSummary {
        class: classification.class,
        applies: applies_at(reload),
        diff: classification.diff.clone(),
        changes: classification.changes.iter().map(ToString::to_string).collect(),
    }
}

/// When `reload`, classified against what runs, takes effect.
fn applies_at(reload: &Classification) -> AppliesAt {
    if !reload.restart.is_empty() {
        AppliesAt::Restart
    } else if reload.applies_mid_turn() {
        AppliesAt::NextStep
    } else {
        AppliesAt::NextTurn
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aw_data::{Defaults, ProcessEnv};
    use aw_engine::Runtime;
    use futures::future::LocalBoxFuture;

    use super::*;
    use crate::chat::{Console, ConsoleSettings};
    use crate::frontend::{Frontend, Status};
    use crate::reload::{ApprovalRequest, ReloadApproval};
    use crate::target::ManifestTarget;

    /// Records what the user would see and whether they were asked.
    #[derive(Default)]
    struct Watching {
        notices: Vec<String>,
        asked: usize,
    }

    impl Frontend for Watching {
        fn status(&mut self, _: Status) {}
        fn notice(&mut self, notice: Notice) {
            self.notices.push(format!("{notice:?}"));
        }
        fn print(&mut self, _: &str) {}
    }

    impl ReloadApproval for Watching {
        fn approve<'a>(
            &'a mut self,
            _: &'a ApprovalRequest,
        ) -> LocalBoxFuture<'a, Result<bool, aw_engine::TerminalError>> {
            self.asked += 1;
            Box::pin(async { Ok(true) })
        }
    }

    impl crate::trust::TrustFrontend for Watching {}

    impl RunFrontend for Watching {
        fn console(&mut self, _: ConsoleSettings) -> Arc<dyn Console> {
            unreachable!("an edit opens no console")
        }
    }

    /// The manifest of the work item: aw's own `aw-tools-fetch` (as a
    /// development build names it) and a driver, the fetch hook's header
    /// written on line 9.
    const MANIFEST: &str = concat!(
        "[aw]\n",
        "manifest = 1\n",
        "defaults = false\n",
        "\n",
        "[[hook]]\n",
        "name = \"fetch\"\n",
        "kind = \"tools\"\n",
        "path = \"COMPONENTS/aw_tools_fetch.wasm\"\n",
        "config = { headers = { \"api.example.com\" = { Accept = \"text/plain\" } } }\n",
        "\n",
        "[[hook]]\n",
        "name = \"driver\"\n",
        "kind = \"driver\"\n",
        "path = \"COMPONENTS/aw_driver_default.wasm\"\n",
    );

    struct Fixture {
        _dir: tempfile::TempDir,
        env: ProcessEnv,
        path: std::path::PathBuf,
        runtime: Runtime,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let components = dir.path().join("components");
            std::fs::create_dir_all(&components).unwrap();
            for file in ["aw_tools_fetch.wasm", "aw_driver_default.wasm"] {
                std::fs::write(components.join(file), b"").unwrap();
            }
            let env = ProcessEnv::new(dir.path())
                .with_var("AW_HOME", dir.path().join("home").to_string_lossy())
                .with_var(aw_data::DEV_COMPONENTS_VAR, components.to_string_lossy())
                .with_var("GH_TOKEN", "ghp_secret");
            let path = dir.path().join("aw.toml");
            let text = MANIFEST.replace("COMPONENTS", &components.to_string_lossy());
            std::fs::write(&path, text).unwrap();
            Fixture {
                _dir: dir,
                env,
                path,
                runtime: Runtime::new().unwrap(),
            }
        }

        fn reloader(&self) -> Reloader<'_> {
            let target = ManifestTarget {
                path: Some(self.path.clone()),
                ..ManifestTarget::default()
            };
            let defaults = Defaults::new(Vec::new());
            let running = target.resolve_with(&self.env, defaults.clone()).unwrap();
            Reloader::builder(&self.runtime, self.env.clone(), target, running)
                .defaults(defaults)
                .chat(true)
                .build()
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).unwrap()
        }
    }

    /// Sets the fetch hook's `headers` to `value`, through preview and then
    /// apply: each must be refused as `Invalid`, nothing written, nobody
    /// asked, nothing shown to the user. The text the model is told.
    fn refused(value: &str) -> String {
        refused_for(value, true)
    }

    fn refused_for(value: &str, declares_config: bool) -> String {
        let f = Fixture::new();
        if !declares_config {
            let custom = f.path.parent().unwrap().join("components/custom.wasm");
            // An empty component with no metadata: enough for the read-only
            // metadata check; the invalid edit must never reach instantiation.
            std::fs::write(&custom, b"\0asm\x0d\0\x01\0").unwrap();
            std::fs::write(&f.path, f.text().replace("aw_tools_fetch.wasm", "custom.wasm")).unwrap();
        }
        let before = f.text();
        let mut reloader = f.reloader();
        let mut frontend = Watching::default();
        let edits = vec![Edit::SetConfig {
            hook: "fetch".into(),
            key: "headers".into(),
            value: value.into(),
        }];
        let mut told = Vec::new();
        for call in [ManifestCall::Preview(edits.clone()), ManifestCall::Apply(edits)] {
            let request = ManifestRequest {
                hook: "manifest".into(),
                call,
            };
            let answer = futures::executor::block_on(reloader.manifest(request, &mut frontend));
            let Err(ManifestRefusal::Invalid(text)) = answer else {
                panic!("{value}: {answer:?}");
            };
            told.push(text);
        }
        assert_eq!(told[0], told[1], "preview and apply tell the same");
        assert_eq!(f.text(), before, "nothing is written");
        assert_eq!(frontend.asked, 0, "nobody is asked");
        assert!(frontend.notices.is_empty(), "{:?}", frontend.notices);
        assert!(reloader.staged.is_none());
        told.remove(0)
    }

    #[test]
    fn the_work_items_malformed_reference_is_refused_as_invalid() {
        let told = refused(r#"{ "api.github.com" = { Authorization = { env = "GH_TOKEN", prefix = "Bearer " } } }"#);
        let mut lines = told.lines();
        assert_eq!(
            lines.next(),
            Some(
                "error[AW0149]: hook `fetch`'s config `headers.\"api.github.com\".Authorization` is not a valid secret reference: it has the unknown key `prefix`"
            )
        );
        assert!(
            lines
                .next()
                .is_some_and(|line| line.starts_with("  --> ") && line.ends_with("aw.toml:9:81")),
            "{told}"
        );
        assert!(
            told.ends_with(
                "help: a secret is written { env = \"NAME\" }, with an optional format: { env = \"NAME\", format = \"Bearer {}\" }"
            ),
            "{told}"
        );
        assert!(!told.contains("ghp_secret"), "{told}");
    }

    #[test]
    fn nested_problems_are_refused_with_their_codes_and_paths() {
        for (value, code, message) in [
            (
                r#"{ "api.github.com" = { Authorization = 1 } }"#,
                "AW0148",
                "hook `fetch`'s config `headers.\"api.github.com\".Authorization` must be a string or a secret { env = \"NAME\" }, not a whole number",
            ),
            (
                r#"{ "api.github.com" = "token" }"#,
                "AW0148",
                "hook `fetch`'s config `headers.\"api.github.com\"` must be a table of names to a string or a secret { env = \"NAME\" }, not a string",
            ),
            (
                r#"{ "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer" } } }"#,
                "AW0151",
                "hook `fetch`'s config `headers.\"api.github.com\".Authorization` has an invalid format: it has no {}",
            ),
            (
                r#"{ "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "{} {}" } } }"#,
                "AW0151",
                "hook `fetch`'s config `headers.\"api.github.com\".Authorization` has an invalid format: it has more than one {}",
            ),
            (
                r#"{ "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {}\n" } } }"#,
                "AW0151",
                "hook `fetch`'s config `headers.\"api.github.com\".Authorization` has an invalid format: it holds a control character, such as a line break",
            ),
            (
                r#"{ "api.github.com" = { Authorization = { Env = "GH_TOKEN" } } }"#,
                "AW0149",
                "hook `fetch`'s config `headers.\"api.github.com\".Authorization` is not a valid secret reference: it is a table without `env`",
            ),
        ] {
            let told = refused(value);
            let first = told.lines().next().unwrap_or_default();
            assert_eq!(first, format!("error[{code}]: {message}"), "{value}");
        }
    }

    #[test]
    fn a_refused_edit_never_quotes_its_secret_template() {
        for value in [
            r#"{ h = { Authorization = { env = "GH_TOKEN", format = "private-template-marker {bad}" } } }"#,
            r#"{ h = { Authorization = { env = "GH_TOKEN", format = "private-template-marker {}", prefix = "x" } } }"#,
        ] {
            let told = refused(value);
            assert!(!told.contains("private-template-marker"), "{told}");
            assert!(!told.contains("ghp_secret"), "{told}");
        }
    }

    #[test]
    fn a_component_without_config_metadata_still_refuses_malformed_edits() {
        let told = refused_for(
            r#"{ h = { Authorization = { env = "GH_TOKEN", prefix = "Bearer " } } }"#,
            false,
        );
        assert!(told.starts_with("error[AW0149]"), "{told}");
    }

    #[test]
    fn a_reference_where_the_component_takes_none_is_refused() {
        let f = Fixture::new();
        let before = f.text();
        let mut reloader = f.reloader();
        let mut frontend = Watching::default();
        let request = ManifestRequest {
            hook: "manifest".into(),
            call: ManifestCall::Apply(vec![Edit::SetConfig {
                hook: "fetch".into(),
                key: "user_agent".into(),
                value: r#"{ env = "GH_TOKEN" }"#.into(),
            }]),
        };
        let answer = futures::executor::block_on(reloader.manifest(request, &mut frontend));
        let Err(ManifestRefusal::Invalid(told)) = answer else {
            panic!("{answer:?}");
        };
        assert!(
            told.starts_with(
                "error[AW0150]: hook `fetch`'s config `user_agent` reads $GH_TOKEN, and `user_agent` takes no secret"
            ),
            "{told}"
        );
        assert!(
            told.contains(
                "help: write a literal value (a string), or put the secret where the component takes one: headers.*.*"
            ),
            "{told}"
        );
        assert_eq!(f.text(), before);
        assert_eq!(frontend.asked, 0);
    }

    #[test]
    fn a_valid_nested_reference_previews_with_its_path() {
        let f = Fixture::new();
        let mut reloader = f.reloader();
        let mut frontend = Watching::default();
        let request = ManifestRequest {
            hook: "manifest".into(),
            call: ManifestCall::Preview(vec![Edit::SetConfig {
                hook: "fetch".into(),
                key: "headers".into(),
                value: r#"{ "api.github.com" = { Authorization = { env = "GH_TOKEN", format = "Bearer {}" } } }"#
                    .into(),
            }]),
        };
        let answer = futures::executor::block_on(reloader.manifest(request, &mut frontend));
        let Ok(ManifestAnswer::Summary(summary)) = answer else {
            panic!("{answer:?}");
        };
        assert!(
            summary
                .changes
                .iter()
                .any(|change| change == "fetch: config headers.\"api.github.com\".Authorization reads $GH_TOKEN (new)"),
            "{:?}",
            summary.changes
        );
        assert!(!format!("{summary:?}").contains("ghp_secret"));
    }
}
