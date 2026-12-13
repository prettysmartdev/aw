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
//! backup; the reload waits for the turn boundary, where the watcher and
//! the reload see the same file and ask nothing again. A failure at any
//! step changes nothing, and a staged edit whose reload cannot apply is
//! undone.

use std::collections::BTreeSet;
use std::path::PathBuf;

use aw_data::manifest::{Classification, Edit, ManifestHistory, ManifestLock, classify, edit};
use aw_data::{Digest, HookOrigin, Lockfile, ResolvedManifest, SourceFile};
use aw_engine::{EditSummary, ManifestAnswer, ManifestCall, ManifestRefusal, ManifestRequest, ReloadTrigger};

use crate::error::AwError;
use crate::frontend::Notice;
use crate::reload::{Ask, Reloader, Staged, Staging};
use crate::run::RunFrontend;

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
                action: "read",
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

    /// `text` resolved as the manifest file, pinned by the lock on disk.
    fn resolve(&self, text: String) -> Result<(ResolvedManifest, Lockfile), Refused> {
        let mut manifest = self
            .target
            .resolve_text(&self.env, self.defaults.clone(), text)
            .map_err(Refused::Invalid)?;
        let lock = Lockfile::load(&manifest.lock_path()).map_err(|error| Refused::Failed(error.into()))?;
        manifest.pin(&lock);
        Ok((manifest, lock))
    }

    /// Checks the config of each hook of `manifest` whose component's keys
    /// this release knows without fetching it (aw's own components), so an
    /// edit that hook could not start with is refused before the user is
    /// asked to approve it. Every other hook is checked once its component
    /// is fetched, before anything is written.
    fn check_known_config(&self, manifest: &ResolvedManifest) -> Result<(), Refused> {
        let components = aw_data::Components::from_env(&self.env);
        for hook in manifest.hooks() {
            if let Some(declared) = components.declared_config(&hook.source) {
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
                action: "read",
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
        let edited = edit(&SourceFile::new(self.path(), base.clone()), edits, &self.below())
            .map_err(|error| Refused::Invalid(error.into()))?;
        let (after, _) = self.resolve(edited.text)?;
        self.check_known_config(&after)?;
        let before = self.staged_manifest();
        self.check_targets(hook, before, &after, &edited.targets)?;
        let batch = classify(before, &after);
        restart(&classify(&self.running, &after))?;
        Ok(summary(&batch))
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
        let held = || {
            Refused::Conflict(AwError::ManifestConflict {
                path: path.clone(),
                held: true,
            })
        };
        let _lock = ManifestLock::try_acquire(&path)
            .map_err(|source| {
                Refused::Failed(AwError::Io {
                    action: "lock",
                    path: path.clone(),
                    source,
                })
            })?
            .ok_or_else(held)?;
        let base = self.base();
        self.check_unchanged(&base)?;
        let history = ManifestHistory::new(self.running.paths().state_dir(), &path);
        let history_failed = |source| {
            Refused::Failed(AwError::Io {
                action: "write",
                path: history.dir().to_path_buf(),
                source,
            })
        };
        let (text, targets, undone, title) = match change {
            Change::Edits(edits) => {
                let edited = edit(&SourceFile::new(&path, base.clone()), &edits, &self.below())
                    .map_err(|error| Refused::Invalid(error.into()))?;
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
        self.check_known_config(&after)?;
        if text == base {
            return Ok(summary(&classify(self.staged_manifest(), &after)));
        }

        // Approve and fetch against what runs, as at the turn boundary.
        let mut approved = self
            .staged
            .as_ref()
            .map(|staged| staged.approved.clone())
            .unwrap_or_default();
        let ask = Ask {
            title,
            declined: "manifest edit declined; nothing changed",
        };
        let lock_path = after.lock_path();
        let lock_before = std::fs::read(&lock_path).ok();
        let (lock_changed, after) = match self.stage(after, &mut lock, &mut approved, ask, frontend).await {
            // Unchanged before anything was fetched: it runs as the running
            // manifest does, whose hooks' kinds are known.
            Ok(Staging::Unchanged(manifest)) if !manifest.is_bound() => (false, self.running.clone()),
            Ok(Staging::Unchanged(manifest)) => (false, *manifest),
            Ok(Staging::Ready(reload, _)) => (reload.prepared.lock_changed(), reload.manifest),
            Ok(Staging::Declined) => return Err(Refused::Declined),
            Err(error @ AwError::ReloadRefused { .. }) => return Err(Refused::NeedsApproval(error)),
            Err(error) => return Err(Refused::Failed(AwError::ReloadFailed { cause: Box::new(error) })),
        };

        // The batch, as it changes what the last edit made.
        let batch = classify(self.staged_manifest(), &after);

        // Nothing is written over a file someone changed meanwhile.
        self.check_unchanged(&base)?;
        let backup = match undone {
            None => Some(history.save(&base, &text).map_err(history_failed)?),
            Some(_) => None,
        };
        let written = aw_data::write_atomic(&path, text.as_bytes())
            .map_err(AwError::io("write", &path))
            .and_then(|()| match lock_changed {
                true => lock.save(&lock_path).map_err(AwError::from),
                false => Ok(()),
            });
        if let Err(error) = written {
            let _ = aw_data::write_atomic(&path, base.as_bytes());
            if let Some(number) = backup {
                let _ = history.remove(number);
            }
            return Err(Refused::Failed(error));
        }
        if let Some(number) = undone {
            let _ = history.remove(number);
        }
        self.writes.record(&[path.clone(), lock_path]);
        let staged = self.staged.take();
        let mut backups = staged.as_ref().map(|staged| staged.backups.clone()).unwrap_or_default();
        backups.extend(backup);
        if let Some(number) = undone {
            backups.retain(|known| *known != number);
        }
        self.staged = Some(Staged {
            text,
            approved,
            before: staged.map_or_else(|| (base, lock_before), |staged| staged.before),
            backups,
            manifest: after,
        });
        self.boundary.reload(ReloadTrigger::Manifest);
        Ok(summary(&batch))
    }
}

/// Refuses a change the running session cannot take.
fn restart(classification: &Classification) -> Result<(), Refused> {
    if classification.restart.is_empty() {
        return Ok(());
    }
    Err(Refused::Failed(AwError::ReloadFailed {
        cause: Box::new(AwError::from(aw_engine::EngineError::NeedsRestart {
            reasons: classification.restart.clone(),
        })),
    }))
}

fn summary(classification: &Classification) -> EditSummary {
    EditSummary {
        class: classification.class,
        diff: classification.diff.clone(),
        changes: classification.changes.iter().map(ToString::to_string).collect(),
    }
}
