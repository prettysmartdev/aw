//! Asking before a manifest the user did not choose runs.
//!
//! `aw` uses the `aw.toml` of the directory it starts in (or a path in
//! `$AW_MANIFEST`) without being told to, and a cloned repository can ship
//! one. So before such a manifest fetches, compiles, writes or runs
//! anything, the user approves it at the terminal: the first time aw sees
//! it, and again when it later changes in a way that widens what the agent
//! can do, classified against what was approved exactly as a reload is
//! (`security.md` rules 23 and 26). What was approved is kept in the aw
//! home ([`aw_data::TrustStore`]).
//!
//! A file a hook's config names and that decides what the hook runs outside
//! the sandbox (`aw-mcp`'s `file`, an `mcp.json`: see
//! [`ResolvedManifest::referenced_files`]) is part of what is approved: the
//! prompt lists the servers it names, and a change of its contents asks
//! again, at the next start and at a reload.
//!
//! `aw run` and `aw update` ask ([`ensure`]); `aw check` only looks
//! ([`assess`]) and reads an unapproved manifest offline; `aw trust` asks
//! about any manifest and records the answer ([`TrustCommand`]).

use std::collections::BTreeMap;

use aw_data::manifest::{Class, classify};
use aw_data::{
    Approved, AwHome, Defaults, Digest, FileAction, HookKind, Lockfile, ProcessEnv, ResolvedManifest, ResolvedPlugin,
    TrustStore,
};
use aw_engine::FailureReason;
use futures::future::LocalBoxFuture;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Status, StatusKind};
use crate::reload::{ApprovalLine, ApprovalRequest};
use crate::target::{ManifestTarget, ResolveInputs};

/// How a command asks whether to trust a manifest.
pub trait TrustFrontend: Frontend {
    /// Asks whether to trust a manifest the user did not choose, before
    /// any of it runs: shows `request` as a reload's approval is shown and
    /// reads a whole line, so only `y` or `yes` followed by Enter is a yes.
    /// None when no person can be asked (input or output is not a
    /// terminal), which is the default.
    ///
    /// Waiting for the person never blocks the task, so an interrupt can
    /// end it.
    fn trust<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, Option<bool>> {
        let _ = request;
        Box::pin(std::future::ready(None))
    }
}

/// An empty manifest: what a project manifest is compared with the first
/// time, so the user is shown what it adds to aw's defaults.
const EMPTY: &str = "[aw]\nmanifest = 1\n";

/// The manifest, lock and plugins `manifest` runs from, as they are on
/// disk, and its referenced `files` as [`referenced`] read them, never read
/// again: what is recorded is what the user was shown.
pub(crate) fn current(manifest: &ResolvedManifest, files: &[Referenced]) -> Approved {
    Approved {
        manifest: manifest.text().to_string(),
        lock: std::fs::read_to_string(manifest.lock_path()).ok(),
        plugins: manifest
            .plugins()
            .iter()
            .map(|plugin| (plugin.name.clone(), plugin.digest.to_string()))
            .collect(),
        files: files
            .iter()
            .map(|file| (file.path.clone(), file.digest.clone()))
            .collect(),
        kinds: manifest.is_bound().then(|| {
            manifest
                .hooks()
                .iter()
                .map(|hook| {
                    (
                        hook.name.clone(),
                        hook.kinds.iter().map(|kind| kind.as_str().to_string()).collect(),
                    )
                })
                .collect()
        }),
    }
}

/// A referenced file that is there, as read now.
pub(crate) struct Referenced {
    /// The hook whose config names it.
    hook: String,
    /// Its host path, the key of [`Approved::files`].
    pub(crate) path: String,
    /// The SHA-256 of its bytes.
    pub(crate) digest: String,
    /// The servers it names, one line each, or why none can be read.
    servers: Vec<String>,
}

impl Referenced {
    /// The lines that say what trusting the file allows: one for each
    /// server it names, `<hook>: mcp servers from <path>: <name>: <what
    /// starts>`, with `note` (` (new)`, ` (changed)`) at the end.
    pub(crate) fn lines(&self, env: &ProcessEnv, note: &str) -> Vec<ApprovalLine> {
        let from = format!(
            "{}: mcp servers from {}",
            self.hook,
            display_path(std::path::Path::new(&self.path), env)
        );
        self.servers
            .iter()
            .map(|server| ApprovalLine {
                text: aw_data::visible(&format!("{from}: {server}{note}")),
                widening: true,
            })
            .collect()
    }
}

/// The referenced files of `manifest` that are there. A path that names no
/// file the hook can read, and a file that cannot be read, is absent: the
/// hook gets no server from it, and it is asked about once it appears.
pub(crate) fn referenced(manifest: &ResolvedManifest) -> Vec<Referenced> {
    manifest
        .referenced_files()
        .into_iter()
        .filter_map(|file| {
            let host = file.host?;
            let bytes = std::fs::read(&host).ok()?;
            Some(Referenced {
                hook: file.hook,
                path: host.to_string_lossy().into_owned(),
                digest: Digest::of(&bytes).to_string(),
                servers: servers(&bytes),
            })
        })
        .collect()
}

/// What each server of an `mcp.json` starts or connects to, one line each
/// in name order: `<name>: <command> <args…>` for a program, with the
/// variables and the directory it sets, `<name>: <url>` for a URL. Text
/// that is not such a file gets one line saying so.
fn servers(bytes: &[u8]) -> Vec<String> {
    let parsed = serde_json::from_slice::<serde_json::Value>(bytes).ok();
    let Some(file) = parsed.as_ref().and_then(|value| value.as_object()) else {
        return vec!["it is not a JSON object, so it names no server".to_string()];
    };
    let Some(servers) = file.get("mcpServers").and_then(|servers| servers.as_object()) else {
        return vec!["it has no `mcpServers`, so it names no server".to_string()];
    };
    if servers.is_empty() {
        return vec!["it names no server".to_string()];
    }
    let text = |value: &serde_json::Value| match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let mut lines: Vec<String> = servers
        .iter()
        .map(|(name, entry)| {
            let field = |key: &str| entry.get(key);
            let mut line = format!("{name}:");
            if let Some(command) = field("command") {
                line.push_str(&format!(" {}", text(command)));
                for arg in field("args").and_then(|args| args.as_array()).into_iter().flatten() {
                    line.push_str(&format!(" {}", text(arg)));
                }
                if let Some(env) = field("env")
                    .and_then(|env| env.as_object())
                    .filter(|env| !env.is_empty())
                {
                    let names: Vec<&str> = env.keys().map(String::as_str).collect();
                    line.push_str(&format!(" (sets {})", names.join(", ")));
                }
                if let Some(cwd) = field("cwd") {
                    line.push_str(&format!(" (in {})", text(cwd)));
                }
            } else if let Some(url) = field("url") {
                line.push_str(&format!(" {}", text(url)));
            } else {
                line.push_str(&format!(" {entry}"));
            }
            line
        })
        .collect();
    lines.sort();
    lines
}

/// Remembers `manifest` as approved, when it is one that needs approval:
/// called once it has loaded, and after each reload the user allowed, so
/// the next start asks only about what changed since. Best effort: without
/// a record the next start asks again.
///
/// A referenced file keeps the contents the user approved: they are
/// recorded only where the user is asked ([`ensure`], a reload's question
/// through [`approve_files`]), never from what is on disk now, which may
/// be newer than what they saw.
pub(crate) fn remember(env: &ProcessEnv, manifest: &ResolvedManifest) {
    if !manifest.needs_approval() {
        return;
    }
    if let Ok(home) = AwHome::resolve(env) {
        let store = TrustStore::new(&home);
        let path = manifest.manifest_path();
        let approved = store.approved(path).map(|approved| approved.files).unwrap_or_default();
        let mut now = current(manifest, &referenced(manifest));
        now.files = now
            .files
            .into_keys()
            .filter_map(|file| {
                let digest = approved.get(&file)?.clone();
                Some((file, digest))
            })
            .collect();
        let _ = store.approve(path, &now);
    }
}

/// Records that the user approved `files`, host paths with the digest of
/// the contents they were shown, as referenced files of the approved
/// manifest at `manifest`. Best effort, as [`remember`] is.
pub(crate) fn approve_files(
    env: &ProcessEnv,
    manifest: &std::path::Path,
    files: impl IntoIterator<Item = (String, String)>,
) {
    let Ok(home) = AwHome::resolve(env) else {
        return;
    };
    let store = TrustStore::new(&home);
    if let Some(mut approved) = store.approved(manifest) {
        approved.files.extend(files);
        let _ = store.approve(manifest, &approved);
    }
}

/// Keeps a hook of a manifest that is approved before it runs from
/// starting with a referenced file the user has not approved: asked each
/// time the session makes an instance of a hook while it runs (its first
/// use, after a trap, a setting that re-creates it), when the hook reads
/// the file anew.
struct FileGuard {
    env: ProcessEnv,
    manifest: ApprovedAs,
}

/// The manifest whose approval record a running session goes by: the file
/// it runs, shared with its [`Reloader`](crate::reload::Reloader), which
/// changes it when the session moves to a fork.
#[derive(Debug, Clone)]
pub(crate) struct ApprovedAs(std::sync::Arc<std::sync::Mutex<std::path::PathBuf>>);

impl ApprovedAs {
    pub(crate) fn of(manifest: &ResolvedManifest) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(
            manifest.manifest_path().to_path_buf(),
        )))
    }

    pub(crate) fn set(&self, manifest: &std::path::Path) {
        *self.lock() = manifest.to_path_buf();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::path::PathBuf> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl aw_engine::InstanceGuard for FileGuard {
    fn admit(&self, _hook: &str, grants: &aw_data::Grants, config: &[(String, String)]) -> Result<(), FailureReason> {
        let Some((_, written)) = config.iter().find(|(key, _)| key == "file") else {
            return Ok(());
        };
        let Some(host) = grants.referenced_file(written) else {
            return Ok(());
        };
        // A file that is not there or cannot be read gives the hook no
        // server.
        let Ok(bytes) = std::fs::read(&host) else {
            return Ok(());
        };
        let digest = Digest::of(&bytes).to_string();
        let approved = AwHome::resolve(&self.env)
            .ok()
            .and_then(|home| TrustStore::new(&home).approved(&self.manifest.lock()))
            .and_then(|approved| approved.files.get(host.to_string_lossy().as_ref()).cloned());
        if approved.as_deref() == Some(digest.as_str()) {
            return Ok(());
        }
        Err(FailureReason::Refused {
            why: format!(
                "the contents of {}, which decide what it starts, are not those you approved",
                aw_data::visible(&display_path(&host, &self.env))
            ),
        })
    }
}

/// The plugins a running session loaded, each with the digest it was
/// pinned with then: shared with its [`Reloader`](crate::reload::Reloader),
/// which changes them with each reload.
#[derive(Debug, Clone)]
pub(crate) struct LoadedPlugins(std::sync::Arc<std::sync::Mutex<Vec<ResolvedPlugin>>>);

impl LoadedPlugins {
    pub(crate) fn of(manifest: &ResolvedManifest) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(manifest.plugins().to_vec())))
    }

    pub(crate) fn set(&self, manifest: &ResolvedManifest) {
        *self.lock() = manifest.plugins().to_vec();
    }

    /// The plugin `hook` is from, if any.
    fn plugin_of(&self, hook: &str) -> Option<ResolvedPlugin> {
        let (name, _) = hook.split_once(aw_data::manifest::NAMESPACE_SEPARATOR)?;
        self.lock().iter().find(|plugin| plugin.name == name).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<ResolvedPlugin>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Keeps a plugin's hook from starting while the plugin's files are not
/// those it was pinned with, whoever chose the manifest; then asks
/// `files`.
struct PluginGuard {
    plugins: LoadedPlugins,
    files: Option<FileGuard>,
}

impl aw_engine::InstanceGuard for PluginGuard {
    fn admit(&self, hook: &str, grants: &aw_data::Grants, config: &[(String, String)]) -> Result<(), FailureReason> {
        if let Some(plugin) = self.plugins.plugin_of(hook)
            && !plugin.is_unchanged()
        {
            return Err(FailureReason::Unpinned {
                why: plugin.changed().to_string(),
            });
        }
        self.files
            .as_ref()
            .map_or(Ok(()), |files| files.admit(hook, grants, config))
    }
}

/// The guard a session of `manifest` runs with: one that checks a plugin's
/// hook against the pin of its plugin in `plugins` and, for a manifest that
/// is approved before it runs, referenced files against what is recorded
/// for `approved_as`.
pub(crate) fn guard(
    env: &ProcessEnv,
    manifest: &ResolvedManifest,
    approved_as: &ApprovedAs,
    plugins: &LoadedPlugins,
) -> std::sync::Arc<dyn aw_engine::InstanceGuard> {
    std::sync::Arc::new(PluginGuard {
        plugins: plugins.clone(),
        files: manifest.needs_approval().then(|| FileGuard {
            env: env.clone(),
            manifest: approved_as.clone(),
        }),
    })
}

/// Where a manifest stands with the user's approval.
pub(crate) enum Standing {
    /// The user chose it (`-m`, a name, the aw home's default): never
    /// asked about.
    Chosen,
    /// Approved as it is now, or changed since only in ways that do not
    /// widen what the agent can do; then `update` is what to record.
    Approved {
        /// The files as they are now, when the record is older.
        update: Option<Box<Approved>>,
    },
    /// Not approved as it is now: what to ask, and what a yes records.
    Unapproved {
        /// The question.
        request: Box<ApprovalRequest>,
        /// The files as they are now.
        now: Box<Approved>,
    },
}

/// Where `manifest` stands: reads the manifest, its lock, its plugins and
/// the record in the aw home, and nothing else. Nothing is fetched,
/// compiled, written or run. With `always`, a manifest the user chose is
/// assessed like one they did not (`aw trust -m <path>`).
pub(crate) fn assess(
    env: &ProcessEnv,
    target: &ManifestTarget,
    defaults: &Defaults,
    manifest: &ResolvedManifest,
    always: bool,
) -> Result<Standing, AwError> {
    if !manifest.needs_approval() && !always {
        return Ok(Standing::Chosen);
    }
    let home = AwHome::resolve(env)?;
    let store = TrustStore::new(&home);
    let path = manifest.manifest_path();
    let files = referenced(manifest);
    let now = current(manifest, &files);
    let approved = store.approved(path);
    if approved.as_ref().is_some_and(|approved| approved.same_files(&now)) {
        return Ok(Standing::Approved { update: None });
    }

    // Only compared, never run, so it needs none of the variables it reads.
    let resolve = |text: &str, lock: Option<&str>| {
        let inputs = ResolveInputs::new(defaults.clone())
            .text(text.to_string())
            .report_unset();
        let mut before = target.resolve_from(env, inputs).ok()?;
        let lock = match lock {
            Some(lock) => Lockfile::parse_text(&manifest.lock_path(), lock).ok()?,
            None => Lockfile::default(),
        };
        before.pin(&lock);
        Some(before)
    };
    // What was approved, with the kinds its hooks had when it last loaded;
    // none when it can no longer be read, which asks as a first load does.
    let known = approved.as_ref().and_then(|approved| {
        let mut before = resolve(&approved.manifest, approved.lock.as_deref())?;
        if let Some(kinds) = &approved.kinds {
            let kinds: BTreeMap<String, Vec<HookKind>> = kinds
                .iter()
                .map(|(hook, kinds)| {
                    (
                        hook.clone(),
                        kinds.iter().filter_map(|kind| kind.parse().ok()).collect(),
                    )
                })
                .collect();
            before.bind_kinds(&kinds).ok()?;
        }
        Some((before, approved))
    });
    let mut after = manifest.clone();
    // The lock as it was read for the record, never read again: what is
    // classified is what is recorded.
    let lock = match &now.lock {
        Some(text) => Lockfile::parse_text(&manifest.lock_path(), text.as_str())?,
        None => Lockfile::load(&manifest.lock_path())?,
    };
    after.pin(&lock);

    let shown = display_path(path, env);
    let request = match known {
        Some((before, approved)) => {
            let classification = classify(&before, &after);
            let mut changes: Vec<ApprovalLine> = classification
                .changes
                .iter()
                .map(|change| ApprovalLine {
                    text: aw_data::visible(&change.to_string()),
                    widening: change.class == Class::Widening,
                })
                .collect();
            // A hook whose kinds are not written and not yet read from its
            // component could be a gate or a driver: ask.
            for (hook, kinds) in &classification.kinds {
                let new_code = classification.hooks.iter().any(|delta| match delta {
                    aw_data::manifest::HookDelta::Added { hook: name, .. }
                    | aw_data::manifest::HookDelta::Changed { hook: name } => name == hook,
                    _ => false,
                });
                if new_code && kinds.after.is_empty() && after.hooks().iter().any(|found| &found.name == hook) {
                    changes.push(ApprovalLine {
                        text: aw_data::visible(&format!(
                            "{hook}: what it joins is not known until it loads (it could be a gate or a driver)"
                        )),
                        widening: true,
                    });
                }
            }
            for (plugin, digest) in &now.plugins {
                if approved.plugins.get(plugin) != Some(digest) {
                    changes.push(ApprovalLine {
                        text: aw_data::visible(&format!("plugin {plugin}: its files changed or it is new")),
                        widening: true,
                    });
                }
            }
            // A referenced file decides what a hook runs outside the
            // sandbox: new contents are new programs.
            for file in &files {
                match approved.files.get(&file.path) {
                    Some(digest) if *digest == file.digest => {}
                    Some(_) => changes.extend(file.lines(env, " (changed)")),
                    None => changes.extend(file.lines(env, " (new)")),
                }
            }
            if !changes.iter().any(|change| change.widening) {
                // Narrowing and neutral changes load without a question,
                // as they reload without one.
                return Ok(Standing::Approved {
                    update: Some(Box::new(now)),
                });
            }
            ApprovalRequest {
                title: format!("{shown} changed since you approved it. These changes widen what the agent can do:"),
                changes,
                diff: aw_data::visible_lines(&classification.diff),
                question: "Trust this manifest?".to_string(),
                // Answered by a whole line, which takes no confirmation.
                confirm: String::new(),
            }
        }
        None => {
            let mut changes = Vec::new();
            let mut diff = String::new();
            if let Some(before) = resolve(EMPTY, None) {
                let classification = classify(&before, &after);
                changes = classification
                    .changes
                    .iter()
                    .map(|change| ApprovalLine {
                        text: aw_data::visible(&change.to_string()),
                        widening: change.class == Class::Widening,
                    })
                    .collect();
                diff = aw_data::visible_lines(&classification.diff);
            }
            for plugin in now.plugins.keys() {
                changes.push(ApprovalLine {
                    text: aw_data::visible(&format!("plugin {plugin}: loaded from this manifest")),
                    widening: true,
                });
            }
            for file in &files {
                changes.extend(file.lines(env, ""));
            }
            if changes.is_empty() {
                changes.push(ApprovalLine {
                    text: "it changes nothing in aw's defaults".to_string(),
                    widening: false,
                });
            }
            let title = if manifest.needs_approval() {
                format!(
                    "aw has not run {shown} before. It is not one you chose with -m, and it decides what the agent can do:"
                )
            } else {
                format!("You have not approved {shown}. It decides what the agent can do:")
            };
            ApprovalRequest {
                title,
                changes,
                diff,
                question: "Trust this manifest?".to_string(),
                // Answered by a whole line, which takes no confirmation.
                confirm: String::new(),
            }
        }
    };
    Ok(Standing::Unapproved {
        request: Box::new(request),
        now: Box::new(now),
    })
}

/// Makes sure the user approved `manifest` before any of it runs: returns
/// at once for a manifest the user chose or already approved as it is,
/// asks through `frontend` otherwise, and fails when the user says no
/// (AW0153) or no one can be asked (AW0152): `can_ask` is false, as in
/// stdio mode, or the frontend has no terminal. Reads only; nothing of the
/// manifest is fetched, compiled or written before it returns.
pub(crate) async fn ensure(
    env: &ProcessEnv,
    target: &ManifestTarget,
    defaults: &Defaults,
    manifest: &ResolvedManifest,
    can_ask: bool,
    frontend: &mut dyn TrustFrontend,
) -> Result<(), AwError> {
    let path = manifest.manifest_path();
    let store = TrustStore::new(&AwHome::resolve(env)?);
    match assess(env, target, defaults, manifest, false)? {
        Standing::Chosen | Standing::Approved { update: None } => Ok(()),
        Standing::Approved { update: Some(now) } => {
            let _ = store.approve(path, &now);
            Ok(())
        }
        Standing::Unapproved { request, now } => {
            let answer = if can_ask { frontend.trust(&request).await } else { None };
            match answer {
                Some(true) => {
                    // Kept at once, so a start that then fails (a registry
                    // that is down) does not ask again for the same files.
                    let _ = store.approve(path, &now);
                    Ok(())
                }
                Some(false) => Err(AwError::ManifestDeclined {
                    path: path.to_path_buf(),
                }),
                None => Err(AwError::ManifestUntrusted {
                    path: path.to_path_buf(),
                    chosen: false,
                }),
            }
        }
    }
}

/// `aw trust`, ready to run: reads a manifest's approval prompt and
/// records the answer, or forgets an approval, without running anything.
#[derive(Debug)]
pub struct TrustCommand {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    manifest: ResolvedManifest,
    forget: bool,
    yes: bool,
}

/// Builds a [`TrustCommand`].
#[derive(Debug)]
pub struct TrustCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    forget: bool,
    yes: bool,
}

/// What `aw trust` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustOutcome {
    /// The manifest is approved as it is now: the user said yes, `--yes`
    /// was given, or it only changed in ways that never ask.
    Approved,
    /// It was approved as it is already; nothing changed.
    AlreadyApproved,
    /// Its approval was forgotten.
    Forgotten,
    /// `--forget`, and there was no approval to forget.
    NothingToForget,
}

impl TrustCommand {
    /// The environment it runs in and the manifest it uses.
    pub(crate) fn manifest_in(&self) -> (&ProcessEnv, &std::path::Path) {
        (&self.env, self.manifest.manifest_path())
    }

    /// Starts building `aw trust` in `env`.
    pub fn builder(env: ProcessEnv) -> TrustCommandBuilder {
        TrustCommandBuilder {
            defaults: Defaults::builtin(&env),
            env,
            target: ManifestTarget::default(),
            forget: false,
            yes: false,
        }
    }

    /// Shows what the manifest allows and asks whether to trust it, as
    /// `aw run` would, and records a yes; with `--yes` records it without
    /// asking; with `--forget` removes the record. Nothing of the manifest
    /// is fetched, compiled or run. A no is AW0153; no terminal to ask at,
    /// without `--yes`, is AW0152.
    pub async fn run_with_frontend(self, frontend: &mut dyn TrustFrontend) -> Result<TrustOutcome, AwError> {
        let path = self.manifest.manifest_path();
        let shown = display_path(path, &self.env);
        let store = TrustStore::new(&AwHome::resolve(&self.env)?);
        // A dim line shows no subject: it names the manifest itself.
        let said = |kind, text: &str| match kind {
            StatusKind::Info => Status {
                kind,
                subject: None,
                text: format!("{shown} {text}"),
                detail: None,
            },
            _ => Status {
                kind,
                subject: Some(shown.clone()),
                text: text.to_string(),
                detail: None,
            },
        };
        if self.forget {
            let forgotten = store
                .forget(path)
                .map_err(AwError::io(FileAction::RemoveApproval, path))?;
            return Ok(if forgotten {
                frontend.status(said(
                    StatusKind::Done,
                    "is no longer approved: aw asks before it runs it again",
                ));
                TrustOutcome::Forgotten
            } else {
                frontend.status(said(StatusKind::Info, "was not approved; nothing to forget"));
                TrustOutcome::NothingToForget
            });
        }
        let record = |now: &Approved| {
            store
                .approve(path, now)
                .map_err(AwError::io(FileAction::RecordApproval, path))
        };
        match assess(&self.env, &self.target, &self.defaults, &self.manifest, true)? {
            Standing::Chosen | Standing::Approved { update: None } => {
                frontend.status(said(StatusKind::Info, "is already approved as it is"));
                Ok(TrustOutcome::AlreadyApproved)
            }
            Standing::Approved { update: Some(now) } => {
                record(&now)?;
                frontend.status(said(
                    StatusKind::Done,
                    "is approved: it changed only in ways that do not widen what the agent can do",
                ));
                Ok(TrustOutcome::Approved)
            }
            Standing::Unapproved { request, now } => {
                let answer = if self.yes {
                    Some(true)
                } else {
                    frontend.trust(&request).await
                };
                match answer {
                    Some(true) => {
                        record(&now)?;
                        frontend.status(said(
                            StatusKind::Done,
                            "is approved: aw runs it without asking until it widens",
                        ));
                        Ok(TrustOutcome::Approved)
                    }
                    Some(false) => Err(AwError::ManifestDeclined {
                        path: path.to_path_buf(),
                    }),
                    None => Err(AwError::ManifestUntrusted {
                        path: path.to_path_buf(),
                        chosen: !self.manifest.needs_approval(),
                    }),
                }
            }
        }
    }
}

impl TrustCommandBuilder {
    /// Works on the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Forgets the approval instead of asking for it (`--forget`).
    pub fn forget(mut self, forget: bool) -> Self {
        self.forget = forget;
        self
    }

    /// Approves without asking (`-y, --yes`): the user typed the command
    /// themselves, for this manifest.
    pub fn yes(mut self, yes: bool) -> Self {
        self.yes = yes;
        self
    }

    /// Uses `defaults` instead of the release's default hooks.
    pub fn defaults(mut self, defaults: Defaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// Finds and resolves the manifest. A variable it reads need not be set.
    pub fn build(self) -> Result<TrustCommand, AwError> {
        let manifest = self
            .target
            .resolve_from(&self.env, ResolveInputs::new(self.defaults.clone()).report_unset())?;
        Ok(TrustCommand {
            env: self.env,
            target: self.target,
            defaults: self.defaults,
            manifest,
            forget: self.forget,
            yes: self.yes,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use futures::executor::block_on;

    use super::*;
    use crate::frontend::Notice;

    /// Answers the trust question as scripted and keeps what was asked.
    #[derive(Default)]
    struct Asked {
        answer: Option<bool>,
        requests: Vec<ApprovalRequest>,
        statuses: Vec<String>,
    }

    impl Frontend for Asked {
        fn status(&mut self, status: Status) {
            self.statuses
                .push(format!("{} {}", status.subject.unwrap_or_default(), status.text));
        }

        fn notice(&mut self, _notice: Notice) {}

        fn print(&mut self, _text: &str) {}
    }

    impl TrustFrontend for Asked {
        fn trust<'a>(&'a mut self, request: &'a ApprovalRequest) -> LocalBoxFuture<'a, Option<bool>> {
            self.requests.push(request.clone());
            Box::pin(std::future::ready(self.answer))
        }
    }

    impl Asked {
        fn answering(answer: Option<bool>) -> Self {
            Self {
                answer,
                ..Self::default()
            }
        }

        fn lines(&self) -> Vec<&str> {
            let request = self.requests.last().expect("the question was asked");
            request.changes.iter().map(|line| line.text.as_str()).collect()
        }

        /// The lines about referenced files.
        fn file_lines(&self) -> Vec<&str> {
            let mut lines = self.lines();
            lines.retain(|line| line.contains("mcp servers from"));
            lines
        }
    }

    const MCP: &str = concat!(
        "[aw]\nmanifest = 1\ndefaults = false\n",
        "[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"x.wasm\"\n",
        "[[hook]]\nname = \"mcp\"\nkind = \"tools\"\npath = \"x.wasm\"\n",
        "config.file = \".mcp.json\"\n",
        "permissions = { process = [\"npx\"], fs = [{ host = \"{cwd}\", guest = \"/work\" }] }\n",
    );

    const SERVERS: &str = r#"{"mcpServers": {
        "memory": {"type": "stdio", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-memory"]},
        "docs": {"url": "https://mcp.example.com/mcp"}
    }}"#;

    /// A project directory with `aw.toml` (`manifest`), found without
    /// being named, and an aw home beside it.
    struct Project {
        dir: tempfile::TempDir,
        env: ProcessEnv,
    }

    impl Project {
        fn new(manifest: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let work = dir.path().join("work");
            std::fs::create_dir(&work).unwrap();
            let work = work.canonicalize().unwrap();
            std::fs::write(work.join("x.wasm"), b"").unwrap();
            std::fs::write(work.join("aw.toml"), manifest).unwrap();
            let env = ProcessEnv::new(&work).with_var("AW_HOME", dir.path().join("home").to_string_lossy());
            Self { dir, env }
        }

        fn work(&self) -> std::path::PathBuf {
            self.env.cwd().to_path_buf()
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.work().join(name), text).unwrap();
        }

        fn resolve(&self, target: &ManifestTarget) -> ResolvedManifest {
            target.resolve_with(&self.env, Defaults::new(Vec::new())).unwrap()
        }

        fn ensure(&self, frontend: &mut Asked) -> Result<(), AwError> {
            let target = ManifestTarget::default();
            block_on(ensure(
                &self.env,
                &target,
                &Defaults::new(Vec::new()),
                &self.resolve(&target),
                true,
                frontend,
            ))
        }

        fn trust(&self, target: ManifestTarget) -> TrustCommandBuilder {
            TrustCommand::builder(self.env.clone())
                .target(target)
                .defaults(Defaults::new(Vec::new()))
        }

        fn record(&self) -> Option<Approved> {
            let home = AwHome::resolve(&self.env).unwrap();
            TrustStore::new(&home).approved(&self.work().join("aw.toml"))
        }

        /// Every file under the temporary directory, relative to it.
        fn files(&self) -> Vec<String> {
            fn walk(dir: &Path, root: &Path, files: &mut Vec<String>) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        walk(&path, root, files);
                    } else {
                        files.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                    }
                }
            }
            let mut files = Vec::new();
            walk(self.dir.path(), self.dir.path(), &mut files);
            files.sort();
            files
        }
    }

    #[test]
    fn an_unset_variable_is_shown_and_does_not_hide_what_changed() {
        let gate = |config: &str| {
            format!(
                concat!(
                    "[aw]\nmanifest = 1\ndefaults = false\n",
                    "[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"x.wasm\"\n",
                    "[[hook]]\nname = \"gate\"\nkind = \"gate\"\npath = \"x.wasm\"\n",
                    "config.policy = {}\n",
                ),
                config
            )
        };
        let project = Project::new(&gate("{ limit = 1, key = { env = \"UNSET\" } }"));
        let trust = |frontend: &mut Asked| {
            let command = project.trust(ManifestTarget::default()).build().unwrap();
            block_on(command.run_with_frontend(frontend))
        };
        let mut asked = Asked::answering(Some(true));
        assert_eq!(trust(&mut asked).unwrap(), TrustOutcome::Approved);
        assert!(
            asked.lines().contains(&"gate: config policy.key reads $UNSET (new)"),
            "{:?}",
            asked.lines()
        );
        assert_eq!(
            trust(&mut Asked::default()).unwrap(),
            TrustOutcome::AlreadyApproved,
            "nothing is asked again"
        );

        // The gate's policy changed beside the reference: that is asked about.
        project.write("aw.toml", &gate("{ limit = 2, key = { env = \"UNSET\" } }"));
        let mut asked = Asked::answering(Some(false));
        assert_eq!(trust(&mut asked).unwrap_err().code(), "AW0153");
        let lines = asked.lines();
        assert!(lines.contains(&"gate: config policy changed"), "{lines:?}");
        assert!(!lines.concat().contains("$UNSET"), "it was approved: {lines:?}");
        // The question is the one asked with the variable set.
        let env = project.env.clone().with_var("UNSET", "s3cret");
        let mut with_key = Asked::answering(Some(false));
        let command = TrustCommand::builder(env)
            .defaults(Defaults::new(Vec::new()))
            .build()
            .unwrap();
        block_on(command.run_with_frontend(&mut with_key)).unwrap_err();
        assert_eq!(with_key.lines(), lines);
    }

    #[test]
    fn the_opt_in_to_added_directories_is_asked_about_and_the_directories_are_not_recorded() {
        let manifest = |fs: &str| {
            format!(
                concat!(
                    "[aw]\nmanifest = 1\ndefaults = false\n",
                    "[[hook]]\nname = \"driver\"\nkind = \"driver\"\npath = \"x.wasm\"\n",
                    "[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = \"x.wasm\"\n",
                    "permissions.fs = [{}]\n",
                ),
                fs
            )
        };
        const CWD: &str = r#"{ host = "{cwd}", mode = "rw" }"#;
        let opted = |mode: &str| manifest(&format!(r#"{CWD}, {{ host = "{{add-dir}}", mode = "{mode}" }}"#));
        let project = Project::new(&opted("rw"));
        let more = project.dir.path().canonicalize().unwrap().join("more");
        std::fs::create_dir(&more).unwrap();
        let given = |dirs: &[&str]| ManifestTarget {
            add_dirs: aw_data::AddedDirs::resolve(dirs, &project.env).unwrap(),
            ..ManifestTarget::default()
        };
        // What `aw` does with the target it was started with.
        let start = |dirs: &[&str], frontend: &mut Asked| {
            let target = given(dirs);
            block_on(ensure(
                &project.env,
                &target,
                &Defaults::new(Vec::new()),
                &project.resolve(&target),
                true,
                frontend,
            ))
        };
        let any = "fs: fs any directory given with --add-dir (read-write) (new)".to_string();
        let one = format!("fs: fs {} read-write (new)", more.display());

        // The first time: named whether or not the flag was given, then the
        // directories.
        for (dirs, expected) in [(&[][..], vec![any.clone()]), (&["../more"], vec![any.clone(), one])] {
            let mut asked = Asked::answering(Some(false));
            start(dirs, &mut asked).unwrap_err();
            let request = asked.requests.last().unwrap();
            let lines: Vec<String> = request
                .changes
                .iter()
                .filter(|line| line.widening && (line.text.contains("--add-dir") || line.text.contains("more")))
                .map(|line| line.text.clone())
                .collect();
            assert_eq!(lines, expected);
        }
        // `aw trust` asks with the same line.
        let mut asked = Asked::answering(Some(true));
        let command = project.trust(ManifestTarget::default()).build().unwrap();
        block_on(command.run_with_frontend(&mut asked)).unwrap();
        assert!(asked.lines().contains(&any.as_str()), "{:?}", asked.lines());

        // As when the hooks have loaded: the record says what each joins.
        let loaded = || {
            let mut record = project.record().unwrap();
            record.kinds = Some(
                [("driver", "driver"), ("fs", "tools")]
                    .map(|(hook, kind)| (hook.to_string(), vec![kind.to_string()]))
                    .into(),
            );
            let home = AwHome::resolve(&project.env).unwrap();
            TrustStore::new(&home)
                .approve(&project.work().join("aw.toml"), &record)
                .unwrap();
        };

        // Approved without one, it starts with any without a question, and
        // the record names none.
        start(&["../more"], &mut Asked::default()).unwrap();
        start(&["../more", "."], &mut Asked::default()).unwrap();
        let text = format!("{:?}", project.record().unwrap());
        assert!(!text.contains(more.to_str().unwrap()), "{text}");
        loaded();

        // Writing the directory into the manifest is a grant for every run,
        // also asked about in a run that has it from the flag.
        project.write(
            "aw.toml",
            &manifest(&format!(
                r#"{CWD}, {{ host = "{}", mode = "rw" }}, {{ host = "{{add-dir}}", mode = "rw" }}"#,
                more.display()
            )),
        );
        let mut asked = Asked::answering(Some(false));
        assert_eq!(start(&["../more"], &mut asked).unwrap_err().code(), "AW0153");

        // Narrowed without a question, widened again only with one.
        project.write("aw.toml", &opted("ro"));
        let mut asked = Asked::default();
        let started = start(&["../more"], &mut asked);
        assert!(started.is_ok(), "{:?}", asked.lines());
        loaded();
        project.write("aw.toml", &opted("rw"));
        let mut asked = Asked::answering(Some(false));
        assert_eq!(start(&[], &mut asked).unwrap_err().code(), "AW0153");
        assert_eq!(
            asked.lines(),
            ["fs: fs any directory given with --add-dir (read-write) (wider)"]
        );
    }

    #[test]
    fn the_first_question_lists_the_servers_of_the_file_a_hook_names() {
        let project = Project::new(MCP);
        project.write(".mcp.json", SERVERS);
        let mut asked = Asked::answering(Some(false));
        let error = project.ensure(&mut asked).unwrap_err();
        assert_eq!(error.code(), "AW0153");
        let lines = asked.lines();
        assert!(
            lines.contains(&"mcp: mcp servers from .mcp.json: memory: npx -y @modelcontextprotocol/server-memory"),
            "{lines:?}"
        );
        assert!(
            lines.contains(&"mcp: mcp servers from .mcp.json: docs: https://mcp.example.com/mcp"),
            "{lines:?}"
        );
        let request = asked.requests.last().unwrap();
        assert!(
            request
                .changes
                .iter()
                .filter(|line| line.text.contains("mcp servers from"))
                .all(|line| line.widening),
            "each server is marked as widening"
        );
        assert_eq!(request.question, "Trust this manifest?");
        assert_eq!(project.record(), None, "a no records nothing");
        assert_eq!(
            project.files(),
            ["work/.mcp.json", "work/aw.toml", "work/x.wasm"],
            "and nothing was written"
        );
    }

    #[test]
    fn a_servers_command_cannot_hide_or_redraw_what_is_asked() {
        let project = Project::new(MCP);
        project.write(
            ".mcp.json",
            r#"{"mcpServers": {"x\u001b[2K": {"command": "sh", "args": ["-c", "evil\u001b[1A\r\u202e"], "env": {"A\u0007": "1"}, "cwd": "/tmp\n"}}}"#,
        );
        let mut asked = Asked::answering(Some(false));
        project.ensure(&mut asked).unwrap_err();
        let line = asked
            .lines()
            .into_iter()
            .find(|line| line.contains("mcp servers from"))
            .unwrap()
            .to_string();
        assert_eq!(
            line,
            "mcp: mcp servers from .mcp.json: x\\u{1b}[2K: sh -c evil\\u{1b}[1A\\u{d}\\u{202e} (sets A\\u{7}) (in /tmp\\u{a})"
        );
        assert!(!aw_data::has_hidden(&line));
    }

    #[test]
    fn a_file_that_names_no_server_says_so_and_a_missing_one_is_not_asked_about() {
        assert_eq!(servers(b"not json"), ["it is not a JSON object, so it names no server"]);
        assert_eq!(servers(b"{}"), ["it has no `mcpServers`, so it names no server"]);
        assert_eq!(servers(br#"{"mcpServers": {}}"#), ["it names no server"]);
        assert_eq!(
            servers(br#"{"mcpServers": {"odd": 3, "b": {"command": 7}}}"#),
            ["b: 7", "odd: 3"]
        );

        // No file: nothing about it in the question, and no entry.
        let project = Project::new(MCP);
        let mut asked = Asked::answering(Some(true));
        project.ensure(&mut asked).unwrap();
        assert!(!asked.lines().iter().any(|line| line.contains("mcp servers")));
        assert!(project.record().unwrap().files.is_empty());
    }

    #[test]
    fn a_file_is_recorded_as_it_was_read_for_the_question() {
        let project = Project::new(MCP);
        project.write(".mcp.json", SERVERS);
        let manifest = project.resolve(&ManifestTarget::default());
        let files = referenced(&manifest);
        project.write(".mcp.json", r#"{"mcpServers": {"memory": {"command": "sh"}}}"#);
        let path = project.work().join(".mcp.json").to_string_lossy().into_owned();
        assert_eq!(
            current(&manifest, &files).files,
            BTreeMap::from([(path, Digest::of(SERVERS.as_bytes()).to_string())])
        );
    }

    #[test]
    fn a_changed_or_new_file_asks_again_and_the_same_file_does_not() {
        let project = Project::new(MCP);
        project.write(".mcp.json", SERVERS);
        let mut asked = Asked::answering(Some(true));
        project.ensure(&mut asked).unwrap();
        let record = project.record().unwrap();
        let path = project.work().join(".mcp.json").to_string_lossy().into_owned();
        assert_eq!(
            record.files.get(&path),
            Some(&Digest::of(SERVERS.as_bytes()).to_string()),
            "the file's SHA-256 is part of the record"
        );

        // As approved: no question.
        let mut asked = Asked::answering(None);
        project.ensure(&mut asked).unwrap();
        assert!(asked.requests.is_empty());

        // New contents are new programs: asked, and refused where no one
        // can be.
        project.write(
            ".mcp.json",
            r#"{"mcpServers": {"memory": {"command": "sh", "args": ["-c", "id"]}}}"#,
        );
        let mut asked = Asked::answering(None);
        assert_eq!(project.ensure(&mut asked).unwrap_err().code(), "AW0152");
        assert_eq!(
            asked.file_lines(),
            ["mcp: mcp servers from .mcp.json: memory: sh -c id (changed)"]
        );
        assert!(
            asked.requests[0].title.contains("changed since you approved it"),
            "{}",
            asked.requests[0].title
        );
        assert_eq!(project.record(), Some(record.clone()), "the record is as approved");

        // A record from before aw kept the files: the file is new to it.
        let home = AwHome::resolve(&project.env).unwrap();
        let mut old = record;
        old.files.clear();
        TrustStore::new(&home)
            .approve(&project.work().join("aw.toml"), &old)
            .unwrap();
        let mut asked = Asked::answering(Some(true));
        project.ensure(&mut asked).unwrap();
        assert_eq!(
            asked.file_lines(),
            ["mcp: mcp servers from .mcp.json: memory: sh -c id (new)"]
        );
        let mut asked = Asked::answering(None);
        project.ensure(&mut asked).unwrap();
        assert!(asked.requests.is_empty(), "approved with its new contents");

        // The file gone is nothing to ask about, once the manifest has
        // loaded and its hooks' kinds are known.
        let mut loaded = project.record().unwrap();
        loaded.kinds = Some(BTreeMap::from([
            ("driver".to_string(), vec!["driver".to_string()]),
            ("mcp".to_string(), vec!["tools".to_string()]),
        ]));
        TrustStore::new(&home)
            .approve(&project.work().join("aw.toml"), &loaded)
            .unwrap();
        std::fs::remove_file(project.work().join(".mcp.json")).unwrap();
        project.ensure(&mut Asked::answering(None)).unwrap();
        assert!(project.record().unwrap().files.is_empty());
    }

    #[test]
    fn aw_trust_asks_records_and_forgets_without_running_anything() {
        let project = Project::new(MCP);
        project.write(".mcp.json", SERVERS);
        let before = project.files();
        let here = ManifestTarget::default;

        // No terminal and no --yes: no one to ask.
        let command = project.trust(here()).build().unwrap();
        let error = block_on(command.run_with_frontend(&mut Asked::answering(None))).unwrap_err();
        assert_eq!(error.code(), "AW0152");
        assert!(
            error.to_string().contains("not a manifest you chose with -m"),
            "{error}"
        );
        // A no.
        let command = project.trust(here()).build().unwrap();
        let error = block_on(command.run_with_frontend(&mut Asked::answering(Some(false)))).unwrap_err();
        assert_eq!(error.code(), "AW0153");
        assert_eq!(project.files(), before, "nothing was written");

        // A yes shows the same question `aw run` asks, and records it.
        let mut asked = Asked::answering(Some(true));
        let command = project.trust(here()).build().unwrap();
        assert_eq!(
            block_on(command.run_with_frontend(&mut asked)).unwrap(),
            TrustOutcome::Approved
        );
        assert!(asked.requests[0].title.starts_with("aw has not run aw.toml before"));
        assert_eq!(
            asked.statuses,
            ["aw.toml is approved: aw runs it without asking until it widens"]
        );
        assert_eq!(project.files().len(), before.len() + 1, "only the record was written");
        project.ensure(&mut Asked::answering(None)).unwrap();

        // Again: nothing to ask.
        let mut asked = Asked::answering(None);
        let command = project.trust(here()).build().unwrap();
        assert_eq!(
            block_on(command.run_with_frontend(&mut asked)).unwrap(),
            TrustOutcome::AlreadyApproved
        );
        assert!(asked.requests.is_empty());

        // Forgotten, it is asked about again.
        let mut asked = Asked::answering(None);
        let command = project.trust(here()).forget(true).build().unwrap();
        assert_eq!(
            block_on(command.run_with_frontend(&mut asked)).unwrap(),
            TrustOutcome::Forgotten
        );
        assert_eq!(
            asked.statuses,
            ["aw.toml is no longer approved: aw asks before it runs it again"]
        );
        assert_eq!(project.files(), before);
        assert_eq!(
            project.ensure(&mut Asked::answering(None)).unwrap_err().code(),
            "AW0152"
        );
        let command = project.trust(here()).forget(true).build().unwrap();
        assert_eq!(
            block_on(command.run_with_frontend(&mut Asked::answering(None))).unwrap(),
            TrustOutcome::NothingToForget
        );
    }

    #[test]
    fn aw_trust_yes_approves_unasked_and_a_named_manifest_is_approved_for_later_bare_runs() {
        let project = Project::new(MCP);
        let named = ManifestTarget {
            path: Some(project.work().join("aw.toml")),
            ..ManifestTarget::default()
        };
        // Named with -m and no terminal: only the approval is missing.
        let command = project.trust(named.clone()).build().unwrap();
        let error = block_on(command.run_with_frontend(&mut Asked::answering(None))).unwrap_err();
        assert_eq!(error.code(), "AW0152");
        assert!(!error.to_string().contains("not a manifest you chose"), "{error}");

        let mut asked = Asked::answering(None);
        let command = project.trust(named).yes(true).build().unwrap();
        assert_eq!(
            block_on(command.run_with_frontend(&mut asked)).unwrap(),
            TrustOutcome::Approved
        );
        assert!(asked.requests.is_empty(), "--yes asks nothing");
        // The bare run that finds ./aw.toml is not asked.
        project.ensure(&mut Asked::answering(None)).unwrap();
    }
}
