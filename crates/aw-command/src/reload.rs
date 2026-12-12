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
    /// The manifest a reload handed to the session, and what to say once
    /// it applies.
    pending: Option<(ResolvedManifest, String)>,
}

impl<'r> Reloader<'r> {
    pub(crate) fn new(
        runtime: &'r Runtime,
        env: ProcessEnv,
        target: ManifestTarget,
        defaults: Defaults,
        flags: BTreeMap<String, String>,
        chat: bool,
        running: ResolvedManifest,
    ) -> Self {
        Self {
            runtime,
            env,
            target,
            defaults,
            flags,
            chat,
            running,
            pending: None,
        }
    }

    /// The manifest to reload to, after asking the user if it widens; none
    /// when nothing changed or the reload did not go ahead, which
    /// `frontend` has been told.
    pub(crate) async fn reload(&mut self, frontend: &mut dyn RunFrontend) -> Option<Reload> {
        match self.prepare(frontend).await {
            Ok(reload) => reload,
            Err(error) => {
                frontend.notice(Notice::Error(error));
                None
            }
        }
    }

    async fn prepare(&mut self, frontend: &mut dyn RunFrontend) -> Result<Option<Reload>, AwError> {
        let failed = |cause: AwError| AwError::ReloadFailed { cause: Box::new(cause) };
        let mut manifest = self
            .target
            .resolve_with(&self.env, self.defaults.clone())
            .map_err(failed)?;
        let lock_path = manifest.lock_path();
        let mut lock = Lockfile::load(&lock_path).map_err(|error| failed(error.into()))?;
        manifest.pin(&lock);

        // Before anything is fetched: a widening change, such as a new
        // registry, is approved first.
        let early = classify(&self.running, &manifest);
        if early.is_empty() {
            return Ok(None);
        }
        restart(&early).map_err(failed)?;
        let mut approved: BTreeSet<String> = BTreeSet::new();
        if early.is_widening() && !self.approve(&early, &mut approved, frontend).await? {
            return Ok(None);
        }

        let prepared = prepare(
            self.runtime,
            &mut manifest,
            &self.env,
            &mut lock,
            LockPolicy::Verify,
            frontend,
        )
        .await
        .map_err(failed)?;
        if prepared.lock_changed() {
            lock.save(&lock_path).map_err(|error| failed(error.into()))?;
        }
        manifest.pin(&lock);
        let settings = settings_of(&manifest, &prepared, &self.flags).map_err(failed)?;

        // The hooks' kinds are known now: what each new hook is decides
        // its class.
        let late = classify(&self.running, &manifest);
        if late.is_empty() {
            self.running = manifest;
            return Ok(None);
        }
        restart(&late).map_err(failed)?;
        let unapproved = late.widening().any(|change| !approved.contains(&change.to_string()));
        if unapproved && !self.approve(&late, &mut approved, frontend).await? {
            return Ok(None);
        }
        self.pending = Some((manifest.clone(), summary(&late)));
        Ok(Some(Reload {
            manifest,
            prepared,
            settings,
        }))
    }

    /// Asks the user to approve `classification`'s widening changes, or
    /// refuses them without a chat. Records the changes approved.
    async fn approve(
        &mut self,
        classification: &Classification,
        approved: &mut BTreeSet<String>,
        frontend: &mut dyn RunFrontend,
    ) -> Result<bool, AwError> {
        if !self.chat {
            return Err(AwError::ReloadRefused {
                changes: classification.widening().map(ToString::to_string).collect(),
            });
        }
        let request = ApprovalRequest::of(classification);
        if frontend.approve(&request).await {
            approved.extend(classification.widening().map(ToString::to_string));
            Ok(true)
        } else {
            frontend.status(Status {
                kind: StatusKind::Info,
                subject: None,
                text: "manifest reload declined; the agent runs as before".to_string(),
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
                if let Some((manifest, summary)) = pending {
                    self.running = manifest;
                    frontend.status(Status {
                        kind: StatusKind::Reloaded,
                        subject: None,
                        text: format!("manifest reloaded: {summary}"),
                        detail: None,
                    });
                }
            }
            Err(error) => frontend.notice(Notice::Error(AwError::ReloadFailed {
                cause: Box::new(error.into()),
            })),
        }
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
pub(crate) async fn watch(files: Vec<PathBuf>, boundary: Arc<TurnBoundary>) {
    let read = || files.iter().map(|file| std::fs::read(file).ok()).collect::<Vec<_>>();
    let mut seen = read();
    let mut changed: Option<Vec<Option<Vec<u8>>>> = None;
    loop {
        tokio::time::sleep(POLL).await;
        let now = read();
        match changed.take() {
            Some(last) if last == now => {
                seen = now;
                boundary.reload(ReloadTrigger::Watcher);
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
