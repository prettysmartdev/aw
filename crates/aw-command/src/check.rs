//! `aw check`: validate a manifest and its components without running them,
//! and compare what each component asks for with what it is granted.

use std::collections::{BTreeMap, BTreeSet};

use aw_data::{
    ConversationAccess, Defaults, Digest, Grants, HookOrigin, Lockfile, Misplaced, PermissionRequest, Preopen,
    ProcessEnv, ResolvedHook, ResolvedManifest, Setting, Settings,
};
use aw_engine::{LockPolicy, Runtime};
use serde::Serialize;

use crate::error::{AwError, display_path};
use crate::frontend::{Frontend, Notice, Status, StatusKind, count};
use crate::prepare::prepare;
use crate::settings::settings_of;
use crate::structured::{Permission, SecretReference, SettingValue};
use crate::target::{ManifestTarget, ResolveInputs};
use crate::trust::Standing;

/// What `aw check` shows.
pub trait CheckFrontend: Frontend {
    /// Shows the checked manifest (stdout).
    fn report(&mut self, report: &CheckReport);
}

/// `aw check`, ready to run.
#[derive(Debug)]
pub struct CheckCommand {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    manifest: ResolvedManifest,
    json: bool,
}

/// Builds a [`CheckCommand`].
#[derive(Debug)]
pub struct CheckCommandBuilder {
    env: ProcessEnv,
    target: ManifestTarget,
    defaults: Defaults,
    json: bool,
}

/// A manifest that passed every check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckReport {
    /// The manifest, as the user knows its path.
    pub manifest: String,
    /// The manifest's absolute path.
    pub manifest_path: String,
    /// Whether the user approved it, when it is a manifest aw asks about
    /// before it runs (one not chosen with `-m` or by name); none for a
    /// manifest the user chose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
    /// Its hooks, in stack order.
    pub hooks: Vec<CheckedHook>,
    /// The variables the hooks' configs read that are not set, one for each
    /// reference: nothing is wrong with the manifest, but `aw run` needs
    /// them.
    pub unset: Vec<UnsetVar>,
}

/// A reference to a variable that is not set; see [`CheckReport::unset`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnsetVar {
    /// The hook whose config reads it.
    pub hook: String,
    /// The variable.
    pub var: String,
    /// Where in the hook's config, such as `headers."api.github.com".Authorization`.
    pub path: String,
}

/// Where a manifest aw asks about stands; see [`CheckReport::approval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Approval {
    /// The user approved it as it is now: every check ran.
    Approved,
    /// Not approved as it is now. It was read and resolved offline:
    /// nothing was fetched, compiled or run, so each hook has no digest,
    /// its kinds are those the manifest writes, and what its component
    /// asks for and its settings are not known.
    NotApproved,
}

/// One hook of a [`CheckReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckedHook {
    /// The hook's name.
    pub name: String,
    /// The kinds whose stacks it joins, each with its stack when not
    /// `main`: `model`, `output, prompt` or `model/cheap`.
    pub kind: String,
    /// Those kinds; none when they are not known, because the component
    /// was not loaded and the manifest does not write them.
    pub kinds: Option<Vec<String>>,
    /// The stack it is in, of each of its kinds.
    pub stack: String,
    /// The short digest of its component; empty when the component was
    /// not loaded ([`Approval::NotApproved`]).
    pub digest: String,
    /// The SHA-256 of its component; none when it was not loaded.
    pub sha256: Option<String>,
    /// What it is granted, one capability each; empty when nothing.
    pub grants: Vec<String>,
    /// What it is granted, field by field, in the same order.
    pub granted_permissions: Vec<Permission>,
    /// What its component asks for and the manifest does not grant.
    pub ungranted: Vec<String>,
    /// The same, field by field, in the same order; none when the component
    /// was not loaded.
    pub ungranted_permissions: Option<Vec<Permission>>,
    /// Its settings, one each: `key = value (where from)`, with the flag
    /// and command that change it.
    pub settings: Vec<String>,
    /// Its settings, field by field, in the same order; none when the
    /// component was not loaded.
    pub setting_values: Option<Vec<SettingValue>>,
    /// Every secret reference in its config, one each, by its full path:
    /// `config headers."api.github.com".Authorization reads $GH_TOKEN`.
    /// The variables' values are never shown.
    pub references: Vec<String>,
    /// Those references, field by field, in the same order.
    pub secret_references: Vec<SecretReference>,
    /// The plugin it comes from, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

impl CheckedHook {
    /// Its digest, labelled: `sha256:<short>`, or `not fetched` when its
    /// component was not loaded.
    pub fn digest_label(&self) -> String {
        if self.digest.is_empty() {
            return "not fetched".to_string();
        }
        format!("sha256:{}", self.digest)
    }

    /// Each ungranted request, saying so.
    pub fn ungranted_lines(&self) -> Vec<String> {
        self.ungranted
            .iter()
            .map(|request| format!("{request} (asked for, not granted)"))
            .collect()
    }
}

impl CheckCommand {
    /// The environment it runs in and the manifest it uses.
    pub(crate) fn manifest_in(&self) -> (&ProcessEnv, &std::path::Path) {
        (&self.env, self.manifest.manifest_path())
    }

    /// Starts building `aw check` in `env`.
    pub fn builder(env: ProcessEnv) -> CheckCommandBuilder {
        CheckCommandBuilder {
            defaults: Defaults::builtin(&env),
            env,
            target: ManifestTarget::default(),
            json: false,
        }
    }

    /// Loads, verifies and links every component, then reports the hooks
    /// and their grants. The lock file is checked, never written.
    ///
    /// A manifest the user did not choose and has not approved as it is
    /// now is only read: nothing of it is fetched from a registry,
    /// compiled or run (`security.md` rule 26). The report then shows its
    /// hooks and their grants as written, and says how to approve it.
    pub async fn run_with_frontend(mut self, frontend: &mut dyn CheckFrontend) -> Result<CheckReport, AwError> {
        let standing = crate::trust::assess(&self.env, &self.target, &self.defaults, &self.manifest, false)?;
        let approval = match standing {
            Standing::Chosen => None,
            Standing::Approved { .. } => Some(Approval::Approved),
            Standing::Unapproved { .. } => return Ok(self.offline(frontend)),
        };
        let runtime = Runtime::new()?;
        let mut lock = Lockfile::load(&self.manifest.lock_path())?;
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
        let unset = self.unset(frontend);
        // Two hooks claiming one flag or command fail the check here.
        let settings = settings_of(&self.manifest, &prepared, &BTreeMap::new())?;
        for misplaced in self.manifest.misplaced(|name| prepared.metadata(name)) {
            frontend.notice(Notice::Warning(misplaced_text(&misplaced)));
        }
        let hooks = self
            .manifest
            .hooks()
            .iter()
            .map(|hook| {
                let (grants, granted_permissions) = grants(hook, &self.env).into_iter().unzip();
                let ungranted: Vec<&PermissionRequest> = prepared
                    .metadata(&hook.name)
                    .map(|metadata| {
                        metadata
                            .permissions
                            .iter()
                            .filter(|request| !request.is_granted(&hook.grants))
                            .collect()
                    })
                    .unwrap_or_default();
                let own = || settings.all().iter().filter(|setting| setting.hook == hook.name);
                CheckedHook {
                    name: hook.name.clone(),
                    kind: match hook.stack.as_str() {
                        "main" => hook.kinds_text(),
                        stack => hook
                            .kinds
                            .iter()
                            .map(|kind| format!("{kind}/{stack}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                    },
                    kinds: Some(hook.kinds.iter().map(ToString::to_string).collect()),
                    stack: hook.stack.to_string(),
                    digest: prepared.digest(&hook.name).map(Digest::short).unwrap_or_default(),
                    sha256: prepared.digest(&hook.name).map(ToString::to_string),
                    grants,
                    granted_permissions,
                    ungranted_permissions: Some(ungranted.iter().map(|request| Permission::from(*request)).collect()),
                    ungranted: ungranted.iter().map(ToString::to_string).collect(),
                    settings: own().map(|setting| setting_line(&settings, setting)).collect(),
                    setting_values: Some(own().map(|setting| setting_value(&settings, setting, hook)).collect()),
                    references: references(hook),
                    secret_references: SecretReference::all(hook),
                    plugin: match &hook.origin {
                        HookOrigin::Plugin { plugin, .. } => Some(plugin.clone()),
                        _ => None,
                    },
                }
            })
            .collect();
        let report = CheckReport {
            manifest: display_path(self.manifest.manifest_path(), &self.env),
            manifest_path: self.manifest.manifest_path().to_string_lossy().into_owned(),
            approval,
            hooks,
            unset,
        };
        if self.json {
            frontend.print(&crate::json(&report));
            return Ok(report);
        }
        frontend.report(&report);
        frontend.status(Status {
            kind: StatusKind::Done,
            subject: Some(report.manifest.clone()),
            text: format!("is valid: {}", count(report.hooks.len(), "hook")),
            detail: approval.map(|_| "approved".to_string()),
        });
        Ok(report)
    }

    /// The variables the manifest reads that are not set. Warns about each
    /// once a hook, unless the report is printed as JSON, which has them.
    fn unset(&self, frontend: &mut dyn CheckFrontend) -> Vec<UnsetVar> {
        let unset: Vec<UnsetVar> = self
            .manifest
            .unset()
            .into_iter()
            .map(|unset| UnsetVar {
                hook: unset.hook,
                var: unset.var,
                path: unset.path.to_string(),
            })
            .collect();
        if !self.json {
            let mut warned = BTreeSet::new();
            for UnsetVar { hook, var, .. } in &unset {
                if warned.insert((hook, var)) {
                    frontend.notice(Notice::Warning(format!(
                        "hook `{hook}` reads {var}, which is not set; `aw run` needs it"
                    )));
                }
            }
        }
        unset
    }

    /// The report of a manifest that is not approved: what the file and
    /// its plugins say, with nothing fetched, compiled or run.
    fn offline(self, frontend: &mut dyn CheckFrontend) -> CheckReport {
        for warning in self.manifest.warnings() {
            frontend.notice(Notice::Warning(crate::error::warning_text(warning)));
        }
        let unset = self.unset(frontend);
        let hooks = self
            .manifest
            .hooks()
            .iter()
            .map(|hook| {
                let kinds: Vec<String> = hook
                    .declared_kinds
                    .iter()
                    .map(|kind| match hook.stack.as_str() {
                        "main" => kind.to_string(),
                        stack => format!("{kind}/{stack}"),
                    })
                    .collect();
                let (grants, granted_permissions) = grants(hook, &self.env).into_iter().unzip();
                CheckedHook {
                    name: hook.name.clone(),
                    kinds: (!kinds.is_empty()).then(|| hook.declared_kinds.iter().map(ToString::to_string).collect()),
                    stack: hook.stack.to_string(),
                    kind: if kinds.is_empty() {
                        "(not known)".to_string()
                    } else {
                        kinds.join(", ")
                    },
                    digest: String::new(),
                    sha256: None,
                    grants,
                    granted_permissions,
                    ungranted: Vec::new(),
                    ungranted_permissions: None,
                    settings: Vec::new(),
                    setting_values: None,
                    references: references(hook),
                    secret_references: SecretReference::all(hook),
                    plugin: match &hook.origin {
                        HookOrigin::Plugin { plugin, .. } => Some(plugin.clone()),
                        _ => None,
                    },
                }
            })
            .collect();
        let report = CheckReport {
            manifest: display_path(self.manifest.manifest_path(), &self.env),
            manifest_path: self.manifest.manifest_path().to_string_lossy().into_owned(),
            approval: Some(Approval::NotApproved),
            hooks,
            unset,
        };
        if self.json {
            frontend.print(&crate::json(&report));
            return report;
        }
        frontend.report(&report);
        frontend.notice(Notice::Warning(format!(
            "{} is not approved, so its components were not fetched or checked: {} as written. Run `aw trust` to read and approve it, or check it in full with -m <path>",
            report.manifest,
            count(report.hooks.len(), "hook")
        )));
        report
    }
}

/// The warning about a hook that asks to stand on top of its stack and does
/// not: what it misses, and what to do.
fn misplaced_text(misplaced: &Misplaced) -> String {
    let Misplaced {
        hook,
        kind,
        stack,
        top,
        others,
        movable,
    } = misplaced;
    let stack = match stack.as_str() {
        "main" => kind.to_string(),
        stack => format!("{kind}/{stack}"),
    };
    let above = match others.as_slice() {
        [] => format!("`{top}` stands above it, so it does not see the calls `{top}` makes or answers itself"),
        [between @ .., last] => {
            let first: String = between.iter().map(|name| format!(", `{name}`")).collect();
            format!(
                "`{top}`{first} and `{last}` stand above it, so it does not see the calls they make or answer themselves"
            )
        }
    };
    let fix = if *movable {
        format!("move its `[[hook]]` entry above `{top}`")
    } else {
        format!("name it in `[aw] remove` and add its component as a new `[[hook]]` entry above `{top}`")
    };
    format!("hook `{hook}` asks to stand first in the `{stack}` stack, but {above}; {fix}")
}

/// `key = value (where from)  --flag  /command`, a secret's value hidden.
fn setting_line(settings: &Settings, setting: &Setting) -> String {
    let value = settings.current(setting).map_or_else(
        || "(unset)".to_string(),
        |current| format!("{} ({})", current.text, current.layer),
    );
    let mut line = format!("setting {} = {value}", setting.decl.key);
    if let Some(flag) = &setting.flag {
        line.push_str(&format!("  --{flag}"));
    }
    if let Some(command) = setting.command.as_ref().filter(|_| setting.runtime) {
        line.push_str(&format!("  /{command}"));
    }
    line
}

/// `setting` of `hook`, field by field: what [`setting_line`] says.
fn setting_value(settings: &Settings, setting: &Setting, hook: &ResolvedHook) -> SettingValue {
    let current = settings.current(setting);
    let secret = setting.decl.secret || hook.config.is_secret(&setting.decl.key);
    SettingValue {
        key: setting.decl.key.clone(),
        source: current.as_ref().map(|current| current.layer.to_string()),
        value: current.filter(|_| !secret).map(|current| current.text),
        secret,
        flag: setting.flag.clone(),
        command: setting.command.clone().filter(|_| setting.runtime),
    }
}

/// Each secret reference in `hook`'s config, by its full path, in path
/// order.
fn references(hook: &ResolvedHook) -> Vec<String> {
    hook.config
        .references()
        .map(|reference| format!("config {} reads ${}", reference.path, reference.var))
        .collect()
}

/// What `hook` is granted, one capability each: as a person reads it, and
/// field by field.
fn grants(hook: &ResolvedHook, env: &ProcessEnv) -> Vec<(String, Permission)> {
    let dir = |preopen: &Preopen| {
        let mode = preopen.mode.as_text();
        let host = display_path(&preopen.host, env);
        let text = if preopen.host.to_str() == Some(preopen.guest.as_str()) {
            // Seen at its host path.
            format!("fs {host} ({mode})")
        } else {
            format!("fs {} = {host} ({mode})", preopen.guest)
        };
        (text, Permission::granted(preopen))
    };
    // The opt-in to `--add-dir`, then the directories it stands for.
    let of = |added: bool| hook.grants.fs.iter().filter(move |preopen| preopen.added == added);
    let add_dirs = hook
        .grants
        .add_dirs
        .map(|mode| (Grants::add_dirs_text(mode), Permission::AddDir { mode: mode.as_text() }));
    let grants = &hook.grants;
    let http = grants.http.iter().cloned().map(PermissionRequest::Http);
    let schemes = grants.schemes.iter().cloned().map(PermissionRequest::Scheme);
    let vars = grants.env.iter().cloned().map(PermissionRequest::Env);
    let programs = grants.process.iter().cloned().map(PermissionRequest::Process);
    let others = [
        (grants.conversation == ConversationAccess::Write).then_some(PermissionRequest::ConversationWrite),
        (grants.status > 0).then_some(PermissionRequest::Status(grants.status)),
        grants.terminal.then_some(PermissionRequest::Terminal),
        grants.manifest.then_some(PermissionRequest::Manifest),
        grants.suggest.then_some(PermissionRequest::Suggest),
        grants.stdio.then_some(PermissionRequest::Stdio),
    ];
    let named = http
        .chain(schemes)
        .chain(vars)
        .chain(programs)
        .chain(others.into_iter().flatten())
        .map(|request| (request.to_string(), Permission::from(&request)));
    of(false)
        .map(dir)
        .chain(add_dirs)
        .chain(of(true).map(dir))
        .chain(named)
        .collect()
}

impl CheckCommandBuilder {
    /// Checks the manifest `target` selects.
    pub fn target(mut self, target: ManifestTarget) -> Self {
        self.target = target;
        self
    }

    /// Prints the report as JSON.
    pub fn json(mut self, json: bool) -> Self {
        self.json = json;
        self
    }

    /// Uses `defaults` instead of the release's default hooks.
    pub fn defaults(mut self, defaults: Defaults) -> Self {
        self.defaults = defaults;
        self
    }

    /// Finds and resolves the manifest. A variable it reads need not be set.
    pub fn build(self) -> Result<CheckCommand, AwError> {
        let manifest = self
            .target
            .resolve_from(&self.env, ResolveInputs::new(self.defaults.clone()).report_unset())?;
        Ok(CheckCommand {
            env: self.env,
            target: self.target,
            defaults: self.defaults,
            manifest,
            json: self.json,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misplaced_hook_is_told_what_it_misses_and_where_to_go() {
        let text = |stack: &str, others: &[&str], movable| {
            misplaced_text(&Misplaced {
                hook: "journal".into(),
                kind: aw_data::HookKind::Model,
                stack: stack.parse().unwrap(),
                top: "retry".into(),
                others: others.iter().map(ToString::to_string).collect(),
                movable,
            })
        };
        assert_eq!(
            text("main", &[], true),
            "hook `journal` asks to stand first in the `model` stack, but `retry` stands above it, so it does not see the calls `retry` makes or answers itself; move its `[[hook]]` entry above `retry`"
        );
        assert_eq!(
            text("cheap", &["cache"], true),
            "hook `journal` asks to stand first in the `model/cheap` stack, but `retry` and `cache` stand above it, so it does not see the calls they make or answer themselves; move its `[[hook]]` entry above `retry`"
        );
        assert_eq!(
            text("main", &["cache", "router"], false),
            "hook `journal` asks to stand first in the `model` stack, but `retry`, `cache` and `router` stand above it, so it does not see the calls they make or answer themselves; name it in `[aw] remove` and add its component as a new `[[hook]]` entry above `retry`"
        );
    }

    #[test]
    fn the_opt_in_to_added_directories_is_shown_before_the_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("work")).unwrap();
        std::fs::create_dir_all(root.join("api")).unwrap();
        let env = ProcessEnv::new(root.join("work")).with_var("AW_HOME", root.join("home").to_string_lossy());
        std::fs::write(
            root.join("work/aw.toml"),
            concat!(
                "[aw]\nmanifest = 1\ndefaults = false\n",
                "[[hook]]\nname = \"x\"\nkind = \"driver\"\npath = \"x.wasm\"\n",
                "permissions = { fs = [{ host = \"{add-dir}\", mode = \"rw\" }, { host = \"{cwd}\" }], env = [\"LANG\"] }\n",
            ),
        )
        .unwrap();
        let lines = |dirs: &[&str]| {
            let target = ManifestTarget {
                add_dirs: aw_data::AddedDirs::resolve(dirs, &env).unwrap(),
                ..ManifestTarget::default()
            };
            let manifest = target.resolve_with(&env, Defaults::new(Vec::new())).unwrap();
            let (lines, permissions): (Vec<String>, Vec<Permission>) =
                grants(&manifest.hooks()[0], &env).into_iter().unzip();
            assert_eq!(lines.len(), permissions.len());
            assert!(permissions.contains(&Permission::AddDir { mode: "read-write" }));
            lines
        };
        const OPT_IN: &str = "fs any directory given with --add-dir (read-write)";
        assert_eq!(lines(&[]), ["fs . (read-only)", OPT_IN, "env LANG"]);
        assert_eq!(
            lines(&["../api"]),
            [
                "fs . (read-only)".to_string(),
                OPT_IN.to_string(),
                format!("fs {} (read-write)", root.join("api").display()),
                "env LANG".to_string()
            ]
        );
    }

    #[test]
    fn every_reference_is_listed_by_its_full_path_without_its_value() {
        let dir = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new(dir.path())
            .with_var("AW_HOME", dir.path().join("home").to_string_lossy())
            .with_var("GH_TOKEN", "ghp_secret")
            .with_var("MCP", "m");
        std::fs::write(dir.path().join("x.wasm"), b"").unwrap();
        let path = dir.path().join("aw.toml");
        std::fs::write(
            &path,
            concat!(
                "[aw]\nmanifest = 1\ndefaults = false\n",
                "[[hook]]\nname = \"x\"\nkind = \"driver\"\npath = \"x.wasm\"\n",
                "[hook.config]\n",
                "api_key = { env = \"MCP\" }\n",
                "fields = [\"a\", { env = \"MCP\" }]\n",
                "[hook.config.headers.\"api.github.com\"]\n",
                "Authorization = { env = \"GH_TOKEN\", format = \"Bearer {}\" }\n",
            ),
        )
        .unwrap();
        let target = ManifestTarget {
            path: Some(path),
            ..ManifestTarget::default()
        };
        let manifest = target.resolve_with(&env, Defaults::new(Vec::new())).unwrap();
        let lines = references(&manifest.hooks()[0]);
        assert_eq!(
            lines,
            [
                "config api_key reads $MCP",
                "config fields[1] reads $MCP",
                "config headers.\"api.github.com\".Authorization reads $GH_TOKEN",
            ]
        );
        assert!(!lines.concat().contains("ghp_secret"));
    }
}
