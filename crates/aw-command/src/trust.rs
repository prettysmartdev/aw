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

use std::collections::BTreeMap;

use aw_data::manifest::{Class, classify};
use aw_data::{Approved, AwHome, Defaults, HookKind, Lockfile, ProcessEnv, ResolvedManifest, TrustStore};

use crate::error::{AwError, display_path};
use crate::reload::{ApprovalLine, ApprovalRequest};
use crate::run::RunFrontend;
use crate::target::ManifestTarget;

/// An empty manifest: what a project manifest is compared with the first
/// time, so the user is shown what it adds to aw's defaults.
const EMPTY: &str = "[aw]\nmanifest = 1\n";

/// The manifest, lock and plugins `manifest` runs from, as they are on disk.
fn current(manifest: &ResolvedManifest) -> Approved {
    Approved {
        manifest: manifest.text().to_string(),
        lock: std::fs::read_to_string(manifest.lock_path()).ok(),
        plugins: manifest
            .plugins()
            .iter()
            .map(|plugin| (plugin.name.clone(), plugin.digest.to_string()))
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

/// Remembers `manifest` as approved, when it is one that needs approval:
/// called once it has loaded, and after each reload the user allowed, so
/// the next start asks only about what changed since. Best effort: without
/// a record the next start asks again.
pub(crate) fn remember(env: &ProcessEnv, manifest: &ResolvedManifest) {
    if !manifest.needs_approval() {
        return;
    }
    if let Ok(home) = AwHome::resolve(env) {
        let _ = TrustStore::new(&home).approve(manifest.manifest_path(), &current(manifest));
    }
}

/// Makes sure the user approved `manifest` before any of it runs: returns
/// at once for a manifest the user chose or already approved as it is,
/// asks through `frontend` otherwise, and fails when the user says no
/// (AW0153) or no one can be asked (AW0152): `can_ask` is false, as in
/// stdio mode, or the frontend has no terminal. Reads only; nothing of the
/// manifest is fetched, compiled or written before it returns.
pub(crate) fn ensure(
    env: &ProcessEnv,
    target: &ManifestTarget,
    defaults: &Defaults,
    manifest: &ResolvedManifest,
    can_ask: bool,
    frontend: &mut dyn RunFrontend,
) -> Result<(), AwError> {
    if !manifest.needs_approval() {
        return Ok(());
    }
    let home = AwHome::resolve(env)?;
    let store = TrustStore::new(&home);
    let path = manifest.manifest_path();
    let now = current(manifest);
    let approved = store.approved(path);
    if approved.as_ref().is_some_and(|approved| approved.same_files(&now)) {
        return Ok(());
    }

    let resolve = |text: &str, lock: Option<&str>| {
        let mut before = target.resolve_text(env, defaults.clone(), text.to_string()).ok()?;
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
    after.pin(&Lockfile::load(&manifest.lock_path())?);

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
            if !changes.iter().any(|change| change.widening) {
                // Narrowing and neutral changes load without a question,
                // as they reload without one.
                let _ = store.approve(path, &now);
                return Ok(());
            }
            ApprovalRequest {
                title: format!("{shown} changed since you approved it. These changes widen what the agent can do:"),
                changes,
                diff: aw_data::visible_lines(&classification.diff),
                question: "Trust this manifest?".to_string(),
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
            if changes.is_empty() {
                changes.push(ApprovalLine {
                    text: "it changes nothing in aw's defaults".to_string(),
                    widening: false,
                });
            }
            ApprovalRequest {
                title: format!(
                    "aw has not run {shown} before. It is not one you chose with -m, and it decides what the agent can do:"
                ),
                changes,
                diff,
                question: "Trust this manifest?".to_string(),
            }
        }
    };
    let answer = if can_ask { frontend.trust(&request) } else { None };
    match answer {
        Some(true) => {
            // Kept at once, so a start that then fails (a registry that is
            // down) does not ask again for the same files.
            let _ = store.approve(path, &now);
            Ok(())
        }
        Some(false) => Err(AwError::ManifestDeclined {
            path: path.to_path_buf(),
        }),
        None => Err(AwError::ManifestUntrusted {
            path: path.to_path_buf(),
        }),
    }
}
