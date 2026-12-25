//! What a reload changes: [`classify`] compares the running manifest with
//! the one on disk, after both are merged through [`crate::layers`], and
//! says whether the change narrows, keeps or widens what the agent can do.
//!
//! The rule it serves (`security.md` rule 23): a running agent's
//! capabilities never widen without a direct decision by the user at the
//! terminal, whatever wrote the manifest. So the class depends only on the
//! merged result, hook by hook, never on how the file was written: removing
//! a hook and adding one of the same name, `replace = true` and editing an
//! entry in place all classify alike.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use super::{ConversationAccess, FsMode, HookKind, SourceRef, StackName};
use crate::config::ConfigRef;
use crate::resolve::{Preopen, ResolvedHook, ResolvedManifest};

/// How a reload changes what the agent can do. Ordered: a classification
/// is the highest class of its changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// It can do less: a hook, grant or limit is removed or lowered.
    Narrowing,
    /// It can do the same: config, order or new hooks with no power.
    Neutral,
    /// It can do more, or its gates, driver or terminal hooks change: the
    /// user must approve it at the terminal.
    Widening,
}

impl Class {
    /// The class as a word: `narrowing`, `neutral` or `widening`.
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Narrowing => "narrowing",
            Class::Neutral => "neutral",
            Class::Widening => "widening",
        }
    }
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One capability gained or lost, or another change a reload makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The hook it concerns; none for the manifest's `[aw]` settings and
    /// sources.
    pub hook: Option<String>,
    /// Its class.
    pub class: Class,
    /// What changes: `http api.github.com:443 (new)`.
    pub text: String,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.hook {
            Some(hook) => write!(f, "{hook}: {}", self.text),
            None => f.write_str(&self.text),
        }
    }
}

/// What a reload does to one hook, for the line that says it was applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDelta {
    /// A hook is added to the stacks of these kinds.
    Added {
        /// The hook.
        hook: String,
        /// The kinds it joins; empty while they are not known.
        kinds: Vec<HookKind>,
    },
    /// A hook is removed.
    Removed {
        /// The hook.
        hook: String,
    },
    /// A hook gets a new instance: its source, config, grants, limits or
    /// kinds change, or the files of the plugin it is from.
    Changed {
        /// The hook.
        hook: String,
    },
    /// A hook keeps its instance and moves: its stack, `uses` or place.
    Moved {
        /// The hook.
        hook: String,
    },
}

impl fmt::Display for HookDelta {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookDelta::Added { hook, kinds } if kinds.is_empty() => write!(f, "{hook} added"),
            HookDelta::Added { hook, kinds } => write!(f, "{hook} added to {}", kinds_text(kinds)),
            HookDelta::Removed { hook } => write!(f, "{hook} removed"),
            HookDelta::Changed { hook } => write!(f, "{hook} changed"),
            HookDelta::Moved { hook } => write!(f, "{hook} moved"),
        }
    }
}

/// What a reload from one manifest to another changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    /// The highest class of [`changes`](Self::changes); neutral when there
    /// are none.
    pub class: Class,
    /// One line per capability gained or lost and per other change, hooks
    /// in the new manifest's order, then removed hooks, then the manifest's
    /// own settings and sources.
    pub changes: Vec<Change>,
    /// What happens to each hook.
    pub hooks: Vec<HookDelta>,
    /// Why the change cannot apply while a session runs, if it cannot: the
    /// driver runs the whole session, and the session's files and log stay
    /// where they started.
    pub restart: Vec<String>,
    /// The unified diff of the manifest file, empty when its text is the
    /// same.
    pub diff: String,
    /// The kinds of every hook either manifest has, by name: before and
    /// after the reload, as [`classify`] worked them out. A list is empty
    /// while the hook's kinds are not known (an unbound hook from a new
    /// source), and for a commands-only hook.
    pub kinds: BTreeMap<String, HookKinds>,
    /// Whether a setting of the manifest's `[aw]` table changes: `defaults`,
    /// `remove`, `requires`, `[aw.paths]`, `[aw.log]`, `[aw.terminal]` or
    /// `[aw.aliases]`.
    pub aw_changed: bool,
}

/// The kinds one hook joins before and after a reload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookKinds {
    /// In the running manifest; empty when the hook is new.
    pub before: Vec<HookKind>,
    /// In the new manifest; empty when the hook is removed.
    pub after: Vec<HookKind>,
}

/// The kinds whose hooks may change between two steps of a turn: none of
/// them runs the loop, owns the terminal or asks the user questions, and
/// every call to one has returned by the driver's step boundary.
const MID_TURN: [HookKind; 4] = [HookKind::Model, HookKind::Context, HookKind::Tools, HookKind::Gate];

impl Classification {
    /// Whether the reload changes nothing: the merged manifests are the
    /// same, whatever happened to the file's text.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.restart.is_empty()
    }

    /// Whether the user must approve the reload.
    pub fn is_widening(&self) -> bool {
        self.class == Class::Widening
    }

    /// The widening changes.
    pub fn widening(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|change| change.class == Class::Widening)
    }

    /// Whether the reload may apply at the driver's step boundary, mid-turn
    /// (`wit.md` rule 10), rather than only at the turn boundary: nothing in
    /// it needs a restart, no `[aw]` setting changes, and every hook it adds,
    /// changes, removes or moves, or that any of its changes concerns, joins
    /// only model, context, tools and gate stacks, before and after. A
    /// reload that changes nothing may apply anywhere. Pure.
    ///
    /// Kinds not known yet count for nothing, so a hook from a new source
    /// passes until it is fetched: classify again once the kinds are bound,
    /// and apply mid-turn only if this still holds.
    pub fn applies_mid_turn(&self) -> bool {
        let mid_turn_kinds = |kinds: &[HookKind]| kinds.iter().all(|kind| MID_TURN.contains(kind));
        let mid_turn = |hook: &str| {
            self.kinds
                .get(hook)
                .is_none_or(|kinds| mid_turn_kinds(&kinds.before) && mid_turn_kinds(&kinds.after))
        };
        self.restart.is_empty()
            && !self.aw_changed
            && self.hooks.iter().all(|delta| match delta {
                HookDelta::Added { hook, kinds } => mid_turn_kinds(kinds) && mid_turn(hook),
                HookDelta::Removed { hook } | HookDelta::Changed { hook } | HookDelta::Moved { hook } => mid_turn(hook),
            })
            && self
                .changes
                .iter()
                .filter_map(|change| change.hook.as_deref())
                .all(mid_turn)
    }
}

/// The kinds whose hooks decide whether gates run, own the terminal or ask
/// the user questions: adding, replacing, removing or moving one widens.
const POWER: [HookKind; 4] = [HookKind::Driver, HookKind::Input, HookKind::Prompt, HookKind::Output];

/// Classifies a reload from `before`, the manifest the session runs, to
/// `after`, both resolved through [`crate::layers`]. Pure: it reads nothing
/// but its arguments.
///
/// Kinds come from each manifest's bound hooks. A hook of an unbound
/// `after` keeps the kinds it has in `before` when its source is the same,
/// else its `kind`; with neither, its kinds are unknown and only its grants
/// and source classify it, so classify again once the kinds are bound.
pub fn classify(before: &ResolvedManifest, after: &ResolvedManifest) -> Classification {
    let mut out = Changes::default();
    let old: BTreeMap<&str, &ResolvedHook> = before.hooks().iter().map(|hook| (hook.name.as_str(), hook)).collect();
    let kinds_before = |hook: &ResolvedHook| kinds_of(before, hook, None);
    let kinds_after = |hook: &ResolvedHook| kinds_of(after, hook, old.get(hook.name.as_str()).copied());

    for hook in after.hooks() {
        let kinds = kinds_after(hook);
        match old.get(hook.name.as_str()) {
            None => added(&mut out, hook, &kinds),
            Some(was) => changed(&mut out, before, after, was, hook, &kinds_before(was), &kinds),
        }
    }
    let new: BTreeSet<&str> = after.hooks().iter().map(|hook| hook.name.as_str()).collect();
    for hook in before.hooks().iter().filter(|hook| !new.contains(hook.name.as_str())) {
        let kinds = kinds_before(hook);
        let class = if kinds.iter().any(|kind| POWER.contains(kind) || *kind == HookKind::Gate) {
            Class::Widening
        } else {
            Class::Narrowing
        };
        let text = if kinds.is_empty() {
            "removed".to_string()
        } else {
            format!("removed from {}", kinds_text(&kinds))
        };
        out.push(Some(&hook.name), class, text);
        out.hooks.push(HookDelta::Removed {
            hook: hook.name.clone(),
        });
    }
    let mut kinds: BTreeMap<String, HookKinds> = BTreeMap::new();
    for hook in before.hooks() {
        kinds.entry(hook.name.clone()).or_default().before = kinds_before(hook);
    }
    for hook in after.hooks() {
        kinds.entry(hook.name.clone()).or_default().after = kinds_after(hook);
    }
    order(&mut out, before, after, &kinds_before, &kinds_after);
    sources(&mut out, before, after);
    let aw_changed = settings(&mut out, before, after);
    restart(&mut out, before, after);

    let class = out
        .changes
        .iter()
        .map(|change| change.class)
        .max()
        .unwrap_or(Class::Neutral);
    Classification {
        class,
        changes: out.changes,
        hooks: out.hooks,
        restart: out.restart,
        diff: unified_diff(before.text(), after.text(), &file_name(after.manifest_path())),
        kinds,
        aw_changed,
    }
}

#[derive(Default)]
struct Changes {
    changes: Vec<Change>,
    hooks: Vec<HookDelta>,
    restart: Vec<String>,
}

impl Changes {
    fn push(&mut self, hook: Option<&str>, class: Class, text: impl Into<String>) {
        let change = Change {
            hook: hook.map(str::to_string),
            class,
            text: text.into(),
        };
        if !self.changes.contains(&change) {
            self.changes.push(change);
        }
    }
}

/// The kinds `hook` of `manifest` joins: its bound kinds, else those of
/// `was` when the source is the same, else its `kind`.
fn kinds_of(manifest: &ResolvedManifest, hook: &ResolvedHook, was: Option<&ResolvedHook>) -> Vec<HookKind> {
    if manifest.is_bound() {
        return hook.kinds.clone();
    }
    match was {
        Some(was) if was.source == hook.source && was.declared_kinds == hook.declared_kinds => was.kinds.clone(),
        _ => hook.declared_kinds.clone(),
    }
}

fn kinds_text(kinds: &[HookKind]) -> String {
    kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>().join(", ")
}

fn has_power(kinds: &[HookKind]) -> bool {
    kinds.iter().any(|kind| POWER.contains(kind))
}

/// A hook only `after` has.
fn added(out: &mut Changes, hook: &ResolvedHook, kinds: &[HookKind]) {
    let name = Some(hook.name.as_str());
    // A new gate is placed above the gates that run, and the host asks the
    // head of the stack: it could allow every call without asking them.
    let class = if has_power(kinds) || kinds.contains(&HookKind::Gate) {
        Class::Widening
    } else {
        Class::Neutral
    };
    let text = if kinds.is_empty() {
        format!("added, from {}", hook.source)
    } else {
        format!("added to {}, from {}", kinds_text(kinds), hook.source)
    };
    out.push(name, class, text);
    grants(out, &hook.name, &crate::Grants::default(), &hook.grants);
    for reference in hook.config.references() {
        out.push(name, Class::Widening, reads(reference));
    }
    limits(out, &hook.name, &crate::Limits::default(), &hook.limits, true);
    out.hooks.push(HookDelta::Added {
        hook: hook.name.clone(),
        kinds: kinds.to_vec(),
    });
}

/// A hook both manifests have.
fn changed(
    out: &mut Changes,
    before: &ResolvedManifest,
    after: &ResolvedManifest,
    was: &ResolvedHook,
    hook: &ResolvedHook,
    kinds_was: &[HookKind],
    kinds: &[HookKind],
) {
    let name = Some(hook.name.as_str());
    let gate = kinds.contains(&HookKind::Gate) || kinds_was.contains(&HookKind::Gate);
    let power = has_power(kinds) || has_power(kinds_was);
    let holds_grants = hook.grants != crate::Grants::default() || was.grants != crate::Grants::default();
    let starts_programs = !hook.grants.process.is_empty() || !was.grants.process.is_empty();
    let mut instance = false;
    let mut moved = false;

    let digest_was = before.digest_of(was);
    let digest = after.digest_of(hook);
    if was.source != hook.source || digest_was != digest {
        instance = true;
        let class = if gate || power || holds_grants {
            Class::Widening
        } else {
            Class::Neutral
        };
        let text = if was.source == hook.source {
            format!("{} has new bytes (new code)", hook.source)
        } else {
            format!("source {} → {} (new code)", was.source, hook.source)
        };
        out.push(name, class, text);
    }

    // A plugin's hook reads and runs the plugin's files, so new ones are
    // new code for it like new bytes of its own.
    if let Some(digest_was) = before.plugin_digest_of(was)
        && let Some(digest) = after.plugin_digest_of(hook)
        && digest_was != digest
    {
        instance = true;
        out.push(name, Class::Widening, "its plugin has new files (new code)");
    }

    if kinds_was != kinds {
        instance = true;
        for kind in kinds.iter().filter(|kind| !kinds_was.contains(kind)) {
            let class = if POWER.contains(kind) || *kind == HookKind::Gate {
                Class::Widening
            } else {
                Class::Neutral
            };
            out.push(name, class, format!("joins {kind} (new)"));
        }
        for kind in kinds_was.iter().filter(|kind| !kinds.contains(kind)) {
            let class = if POWER.contains(kind) || *kind == HookKind::Gate {
                Class::Widening
            } else {
                Class::Narrowing
            };
            out.push(name, class, format!("leaves {kind}"));
        }
    }

    if was.stack != hook.stack {
        moved = true;
        let class = if gate || power { Class::Widening } else { Class::Neutral };
        out.push(name, class, format!("stack {} → {}", was.stack, hook.stack));
    }

    if was.uses != hook.uses {
        moved = true;
        let all: BTreeSet<&HookKind> = was.uses.keys().chain(hook.uses.keys()).collect();
        for kind in all {
            let from = was.uses.get(kind).cloned().unwrap_or_else(StackName::main);
            let to = hook.uses.get(kind).cloned().unwrap_or_else(StackName::main);
            if from == to {
                continue;
            }
            let class = if *kind == HookKind::Gate || POWER.contains(kind) {
                Class::Widening
            } else {
                Class::Neutral
            };
            out.push(name, class, format!("uses {kind} stack {from} → {to}"));
        }
    }

    // A secret widens wherever it newly goes: a new reference, the same
    // variable at a new path (another host, another header) or a new
    // variable at the same path. Only `(path, var)` counts, so a change to
    // a reference's `format` alone, reordering and removal do not widen.
    let refs_was: BTreeSet<&ConfigRef> = was.config.references().collect();
    let refs: BTreeSet<&ConfigRef> = hook.config.references().collect();
    for reference in refs.difference(&refs_was) {
        instance = true;
        out.push(name, Class::Widening, reads(reference));
    }
    let keys: BTreeSet<&str> = was.config.keys().chain(hook.config.keys()).collect();
    for key in keys {
        // Equal resolved values can still differ in what they read, as when
        // a literal becomes a secret of the same value.
        let under = |reference: &&&ConfigRef| reference.path.top() == key;
        let secret_moved = !refs.iter().filter(under).eq(refs_was.iter().filter(under));
        if was.config.same_value(&hook.config, key) && !secret_moved {
            continue;
        }
        instance = true;
        // A gate's config is its policy, so changing it is replacing the
        // gate. The config of a hook that may start programs chooses what
        // they run (an MCP server's command line, a shell's wrapper), which
        // no grant check bounds the way an `http` grant bounds a URL.
        let class = if gate || starts_programs {
            Class::Widening
        } else {
            Class::Neutral
        };
        let text = match (was.config.contains(key), hook.config.contains(key)) {
            (false, true) => format!("config {key} set"),
            (true, false) => format!("config {key} removed"),
            _ => format!("config {key} changed"),
        };
        out.push(name, class, text);
    }

    if was.grants != hook.grants {
        instance = true;
        grants(out, &hook.name, &was.grants, &hook.grants);
    }
    if was.limits != hook.limits {
        instance = true;
        limits(out, &hook.name, &was.limits, &hook.limits, false);
    }
    if was.settings != hook.settings {
        // A gate's settings say whether its policy may change while the
        // agent runs, so they are part of the policy.
        let class = if gate { Class::Widening } else { Class::Neutral };
        out.push(name, class, "settings changed");
    }

    if instance {
        out.hooks.push(HookDelta::Changed {
            hook: hook.name.clone(),
        });
    } else if moved {
        out.hooks.push(HookDelta::Moved {
            hook: hook.name.clone(),
        });
    }
}

/// The line for a reference a hook newly reads:
/// `config headers."api.github.com".Authorization reads $GH_TOKEN (new)`.
fn reads(reference: &ConfigRef) -> String {
    format!("config {} reads ${} (new)", reference.path, reference.var)
}

/// Grants gained (widening) and lost (narrowing) from `was` to `now`.
fn grants(out: &mut Changes, hook: &str, was: &crate::Grants, now: &crate::Grants) {
    let name = Some(hook);
    let gained = |out: &mut Changes, added: bool| {
        for preopen in now.fs.iter().filter(|preopen| preopen.added == added) {
            if !was.fs.iter().any(|old| covers(old, preopen)) {
                let mut known = was.fs.iter().filter(|old| added || !old.added);
                let wider = known.any(|old| covers(preopen, old));
                let note = if wider { "wider" } else { "new" };
                let text = format!("fs {} {} ({note})", preopen.host.display(), preopen.mode.as_text());
                out.push(name, Class::Widening, text);
            }
        }
    };
    let lost = |out: &mut Changes, added: bool| {
        for preopen in was.fs.iter().filter(|preopen| preopen.added == added) {
            if !now.fs.iter().any(|new| covers(new, preopen)) {
                let text = format!("fs {} {} (removed)", preopen.host.display(), preopen.mode.as_text());
                out.push(name, Class::Narrowing, text);
            }
        }
    };
    gained(out, false);
    // The opt-in to `--add-dir` is a grant of its own, so gaining it widens
    // also in a run that gives no directory; those given come after it.
    let opt_in = crate::Grants::add_dirs_text;
    match (was.add_dirs, now.add_dirs) {
        (None, Some(mode)) => out.push(name, Class::Widening, format!("{} (new)", opt_in(mode))),
        (Some(FsMode::ReadOnly), Some(mode @ FsMode::ReadWrite)) => {
            out.push(name, Class::Widening, format!("{} (wider)", opt_in(mode)));
        }
        _ => {}
    }
    gained(out, true);
    lost(out, false);
    match (was.add_dirs, now.add_dirs) {
        (Some(mode), None) | (Some(mode @ FsMode::ReadWrite), Some(FsMode::ReadOnly)) => {
            out.push(name, Class::Narrowing, format!("{} (removed)", opt_in(mode)));
        }
        _ => {}
    }
    lost(out, true);
    let list = |items: &[String]| items.iter().cloned().collect::<BTreeSet<_>>();
    let http = |grants: &crate::Grants| {
        grants
            .http
            .iter()
            .map(|grant| {
                if grant.is_pattern() {
                    format!("{grant} (pattern)")
                } else {
                    grant.to_string()
                }
            })
            .collect::<BTreeSet<_>>()
    };
    set(out, hook, "http", &http(was), &http(now));
    set(out, hook, "scheme", &list(&was.schemes), &list(&now.schemes));
    set(out, hook, "env", &list(&was.env), &list(&now.env));
    set(out, hook, "process", &list(&was.process), &list(&now.process));
    match (was.conversation, now.conversation) {
        (ConversationAccess::Read, ConversationAccess::Write) => {
            out.push(name, Class::Widening, "conversation write (new)");
        }
        (ConversationAccess::Write, ConversationAccess::Read) => {
            out.push(name, Class::Narrowing, "conversation write (removed)");
        }
        _ => {}
    }
    if now.status > was.status {
        out.push(
            name,
            Class::Widening,
            format!("status {} lines (was {})", now.status, was.status),
        );
    } else if now.status < was.status {
        out.push(
            name,
            Class::Narrowing,
            format!("status {} lines (was {})", now.status, was.status),
        );
    }
    match (was.terminal, now.terminal) {
        (false, true) => out.push(name, Class::Widening, "terminal (new)"),
        (true, false) => out.push(name, Class::Narrowing, "terminal (removed)"),
        _ => {}
    }
    match (was.manifest, now.manifest) {
        (false, true) => out.push(name, Class::Widening, "manifest (new)"),
        (true, false) => out.push(name, Class::Narrowing, "manifest (removed)"),
        _ => {}
    }
    match (was.suggest, now.suggest) {
        (false, true) => out.push(name, Class::Widening, "suggest (new)"),
        (true, false) => out.push(name, Class::Narrowing, "suggest (removed)"),
        _ => {}
    }
    match (was.stdio, now.stdio) {
        (false, true) => out.push(name, Class::Widening, "stdio (new)"),
        (true, false) => out.push(name, Class::Narrowing, "stdio (removed)"),
        _ => {}
    }
}

fn set(out: &mut Changes, hook: &str, what: &str, was: &BTreeSet<String>, now: &BTreeSet<String>) {
    for item in now.difference(was) {
        out.push(Some(hook), Class::Widening, format!("{what} {item} (new)"));
    }
    for item in was.difference(now) {
        out.push(Some(hook), Class::Narrowing, format!("{what} {item} (removed)"));
    }
}

/// Whether `wide` gives at least what `narrow` gives: the same directory or
/// one above it, with at least its access. A directory the user gave with
/// `--add-dir` never gives what the manifest grants itself: it is theirs for
/// one run, and writing the same directory into the manifest gives it to
/// every later one.
fn covers(wide: &Preopen, narrow: &Preopen) -> bool {
    narrow.host.starts_with(&wide.host)
        && (wide.mode == FsMode::ReadWrite || narrow.mode == FsMode::ReadOnly)
        && (narrow.added || !wide.added)
}

/// Limits raised (widening) and lowered (narrowing). For a new hook, only
/// limits above the defaults are listed.
fn limits(out: &mut Changes, hook: &str, was: &crate::Limits, now: &crate::Limits, new: bool) {
    let mut compare = |what: &str, from: u64, to: u64, unit: &str| {
        if to > from {
            out.push(
                Some(hook),
                Class::Widening,
                format!("limit {what} {to}{unit} (was {from}{unit})"),
            );
        } else if to < from && !new {
            out.push(
                Some(hook),
                Class::Narrowing,
                format!("limit {what} {to}{unit} (was {from}{unit})"),
            );
        }
    };
    compare("memory", u64::from(was.memory_mb), u64::from(now.memory_mb), " MiB");
    compare("call time", was.call_timeout_ms, now.call_timeout_ms, " ms");
}

/// The order of hooks both manifests have, in every stack where order
/// decides: gates and the driver's, input, prompt and output stacks widen
/// when reordered, other stacks are neutral.
fn order(
    out: &mut Changes,
    before: &ResolvedManifest,
    after: &ResolvedManifest,
    kinds_before: &dyn Fn(&ResolvedHook) -> Vec<HookKind>,
    kinds_after: &dyn Fn(&ResolvedHook) -> Vec<HookKind>,
) {
    let common: BTreeSet<&str> = before
        .hooks()
        .iter()
        .map(|hook| hook.name.as_str())
        .filter(|name| after.hook(name).is_some())
        .collect();
    for kind in HookKind::ALL {
        let stacks = |manifest: &ResolvedManifest, kinds: &dyn Fn(&ResolvedHook) -> Vec<HookKind>| {
            let mut stacks: BTreeMap<StackName, Vec<String>> = BTreeMap::new();
            for hook in manifest.hooks() {
                if common.contains(hook.name.as_str()) && kinds(hook).contains(&kind) {
                    stacks.entry(hook.stack.clone()).or_default().push(hook.name.clone());
                }
            }
            stacks
        };
        let (was, now) = (stacks(before, kinds_before), stacks(after, kinds_after));
        for (stack, names) in &now {
            let Some(old) = was.get(stack) else { continue };
            let old: Vec<&String> = old.iter().filter(|name| names.contains(name)).collect();
            let new: Vec<&String> = names.iter().filter(|name| old.contains(name)).collect();
            if old != new {
                let class = if kind == HookKind::Gate || POWER.contains(&kind) {
                    Class::Widening
                } else {
                    Class::Neutral
                };
                let order: Vec<&str> = new.iter().map(|name| name.as_str()).collect();
                out.push(
                    None,
                    class,
                    format!("{kind} stack {stack} reordered: {}", order.join(", ")),
                );
                for name in new {
                    if !out.hooks.iter().any(|delta| delta_hook(delta) == name) {
                        out.hooks.push(HookDelta::Moved { hook: name.clone() });
                    }
                }
            }
        }
    }
}

fn delta_hook(delta: &HookDelta) -> &str {
    match delta {
        HookDelta::Added { hook, .. }
        | HookDelta::Removed { hook }
        | HookDelta::Changed { hook }
        | HookDelta::Moved { hook } => hook,
    }
}

/// Registries, and directories outside the manifest's, that `after` reads
/// and `before` did not: the host would fetch or read a location the
/// manifest's writer chose, and a reference can carry data out.
fn sources(out: &mut Changes, before: &ResolvedManifest, after: &ResolvedManifest) {
    let registries = |manifest: &ResolvedManifest| {
        manifest
            .hooks()
            .iter()
            .filter_map(|hook| match &hook.source {
                SourceRef::Oci { reference, .. } => Some(reference.registry.clone()),
                SourceRef::Path { .. } => None,
            })
            .collect::<BTreeSet<_>>()
    };
    let known = registries(before);
    for registry in registries(after).difference(&known) {
        out.push(None, Class::Widening, format!("registry {registry} (new)"));
    }
    // A registry in use vouches only for the repositories in use: anyone
    // can publish to another repository of a public registry.
    let repositories = |manifest: &ResolvedManifest| {
        manifest
            .hooks()
            .iter()
            .filter_map(|hook| match &hook.source {
                SourceRef::Oci { reference, .. } => Some((reference.registry.clone(), reference.repository.clone())),
                SourceRef::Path { .. } => None,
            })
            .collect::<BTreeSet<_>>()
    };
    let used = repositories(before);
    for (registry, repository) in repositories(after).difference(&used) {
        if known.contains(registry) {
            out.push(
                None,
                Class::Widening,
                format!("repository {registry}/{repository} (new)"),
            );
        }
    }
    let dir = after.directory();
    let dirs: BTreeSet<std::path::PathBuf> = before
        .hooks()
        .iter()
        .filter_map(|hook| match &hook.source {
            SourceRef::Path { resolved, .. } => normal(resolved).parent().map(Path::to_path_buf),
            SourceRef::Oci { .. } => None,
        })
        .collect();
    for hook in after.hooks() {
        if let SourceRef::Path { resolved, .. } = &hook.source {
            let path = normal(resolved);
            let known = path.parent().is_some_and(|parent| dirs.contains(parent));
            if !inside(&path, dir) && !known {
                out.push(
                    Some(&hook.name),
                    Class::Widening,
                    format!("path {} outside the manifest's directory (new)", path.display()),
                );
            }
        }
    }
}

/// Whether `path` is inside `dir`, `..` resolved lexically.
fn inside(path: &Path, dir: &Path) -> bool {
    normal(path).starts_with(normal(dir))
}

/// `path` with `.` and `..` resolved lexically.
fn normal(path: &Path) -> std::path::PathBuf {
    let mut parts: Vec<std::path::Component<'_>> = Vec::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            part => parts.push(part),
        }
    }
    parts.into_iter().collect()
}

/// The manifest's `[aw]` settings; whether any of them changes.
fn settings(out: &mut Changes, before: &ResolvedManifest, after: &ResolvedManifest) -> bool {
    let count = out.changes.len();
    match (before.uses_defaults(), after.uses_defaults()) {
        (true, false) => out.push(None, Class::Widening, "[aw] defaults = false (new)"),
        (false, true) => out.push(None, Class::Neutral, "[aw] defaults = true"),
        _ => {}
    }
    let was: BTreeSet<&String> = before.removed().iter().collect();
    for name in after.removed().iter().filter(|name| !was.contains(name)) {
        out.push(None, Class::Widening, format!("[aw] remove {name} (new)"));
    }
    if before.requires() != after.requires() {
        out.push(
            None,
            Class::Widening,
            format!("[aw] requires = {}", after.requires().unwrap_or("(none)")),
        );
    }
    if before.paths() != after.paths() {
        out.push(None, Class::Widening, "[aw.paths] changed");
    }
    if before.log().file != after.log().file {
        let file = after
            .log()
            .file
            .as_ref()
            .map_or_else(|| "(default)".to_string(), |file| file.display().to_string());
        out.push(None, Class::Widening, format!("[aw.log] file = {file}"));
    } else if before.log() != after.log() {
        out.push(None, Class::Neutral, "[aw.log] levels changed");
    }
    if before.terminal() != after.terminal() {
        out.push(None, Class::Neutral, "[aw.terminal] changed");
    }
    if before.aliases() != after.aliases() {
        out.push(None, Class::Neutral, "[aw.aliases] changed");
    }
    // A name taken out of `remove` pushes no line here, and `push` drops a
    // line equal to one already there.
    let removed = |manifest: &ResolvedManifest| manifest.removed().iter().cloned().collect::<BTreeSet<String>>();
    out.changes.len() > count
        || before.uses_defaults() != after.uses_defaults()
        || removed(before) != removed(after)
        || before.log() != after.log()
        || before.paths() != after.paths()
}

/// What a running session cannot take on.
fn restart(out: &mut Changes, before: &ResolvedManifest, after: &ResolvedManifest) {
    let driver = |manifest: &ResolvedManifest| {
        manifest
            .hooks()
            .iter()
            .find(|hook| kinds_of(manifest, hook, before.hook(&hook.name)).contains(&HookKind::Driver))
            .cloned()
    };
    match (driver(before), driver(after)) {
        (Some(was), Some(now)) => {
            let same = was.name == now.name
                && was.source == now.source
                && before.digest_of(&was) == after.digest_of(&now)
                && before.plugin_digest_of(&was) == after.plugin_digest_of(&now)
                && was.config == now.config
                && was.grants == now.grants
                && was.limits == now.limits
                && was.uses == now.uses;
            if !same {
                out.restart.push(format!("the driver `{}` changes", now.name));
            }
        }
        (None, None) => {}
        _ => out.restart.push("the driver changes".to_string()),
    }
    if before.paths() != after.paths() {
        out.restart
            .push("[aw.paths] changes where the session's files are".to_string());
    }
    if before.log() != after.log() {
        out.restart.push("[aw.log] changes the session's log".to_string());
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The longest file [`unified_diff`] compares line by line; a longer one is
/// shown as replaced whole.
const MAX_DIFF_LINES: usize = 4_000;

/// The unified diff from `old` to `new`, three lines of context, with
/// `name` in its header; empty when they are the same.
pub fn unified_diff(old: &str, new: &str, name: &str) -> String {
    if old == new {
        return String::new();
    }
    let old = crate::config::redact_formats(old);
    let new = crate::config::redact_formats(new);
    if old == new {
        return format!("--- {name}\n+++ {name}\nsecret format changed (redacted)\n");
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let ops = if a.len() <= MAX_DIFF_LINES && b.len() <= MAX_DIFF_LINES {
        diff_lines(&a, &b)
    } else {
        a.iter()
            .map(|_| Op::Delete)
            .chain(b.iter().map(|_| Op::Insert))
            .collect()
    };
    // Each op with its position in `a` and `b` before it applies.
    let mut positions = Vec::with_capacity(ops.len());
    let (mut i, mut j) = (0, 0);
    for op in &ops {
        positions.push((i, j, *op));
        match op {
            Op::Equal => {
                i += 1;
                j += 1;
            }
            Op::Delete => i += 1,
            Op::Insert => j += 1,
        }
    }
    const CONTEXT: usize = 3;
    let changed: Vec<usize> = positions
        .iter()
        .enumerate()
        .filter(|(_, (_, _, op))| *op != Op::Equal)
        .map(|(index, _)| index)
        .collect();
    let mut out = format!("--- {name}\n+++ {name}\n");
    let mut index = 0;
    while index < changed.len() {
        let start = changed[index].saturating_sub(CONTEXT);
        let mut end = changed[index];
        while index < changed.len() && changed[index] <= end + 2 * CONTEXT + 1 {
            end = changed[index];
            index += 1;
        }
        let end = (end + CONTEXT + 1).min(positions.len());
        let hunk = &positions[start..end];
        let (a_start, b_start, _) = hunk[0];
        let a_len = hunk.iter().filter(|(_, _, op)| *op != Op::Insert).count();
        let b_len = hunk.iter().filter(|(_, _, op)| *op != Op::Delete).count();
        let from = |start: usize, len: usize| if len == 0 { start } else { start + 1 };
        out.push_str(&format!(
            "@@ -{},{a_len} +{},{b_len} @@\n",
            from(a_start, a_len),
            from(b_start, b_len)
        ));
        for (i, j, op) in hunk {
            match op {
                Op::Equal => out.push_str(&format!(" {}\n", a[*i])),
                Op::Delete => out.push_str(&format!("-{}\n", a[*i])),
                Op::Insert => out.push_str(&format!("+{}\n", b[*j])),
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

/// A shortest edit script from `a` to `b`, by longest common subsequence.
fn diff_lines(a: &[&str], b: &[&str]) -> Vec<Op> {
    let (n, m) = (a.len(), b.len());
    // lcs[i][j]: the longest common subsequence of a[i..] and b[j..].
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push(Op::Equal);
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            ops.push(Op::Insert);
            j += 1;
        } else {
            ops.push(Op::Delete);
            i += 1;
        }
    }
    // Deletions read better before the insertions that replace them.
    let mut k = 0;
    while k < ops.len() {
        if ops[k] == Op::Insert {
            let start = k;
            while k < ops.len() && ops[k] == Op::Insert {
                k += 1;
            }
            let mut deletes = 0;
            while k < ops.len() && ops[k] == Op::Delete {
                k += 1;
                deletes += 1;
            }
            if deletes > 0 {
                for (offset, op) in ops[start..k].iter_mut().enumerate() {
                    *op = if offset < deletes { Op::Delete } else { Op::Insert };
                }
            }
        } else {
            k += 1;
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defaults::{DefaultHook, Defaults};
    use crate::env::ProcessEnv;
    use crate::home::AwHome;
    use crate::manifest::{Manifest, ManifestError};
    use crate::source::SourceFile;

    struct Fixture {
        dir: tempfile::TempDir,
        env: ProcessEnv,
        home: AwHome,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let env = ProcessEnv::new(dir.path())
                .with_var("AW_HOME", dir.path().join("home").to_str().unwrap())
                .with_var("GH_TOKEN", "ghp_s3cret")
                .with_var("KEY_A", "a")
                .with_var("KEY_B", "b");
            let home = AwHome::resolve(&env).unwrap();
            Self { dir, env, home }
        }

        /// `body` after the `[aw]` header, resolved over the defaults and
        /// bound: a hook joins its `kind`, a default the kind it is named
        /// after (`ui` joins output and prompt).
        fn resolve(&self, aw: &str, body: &str) -> ResolvedManifest {
            let mut resolved = self.unbound(aw, body);
            let kinds = resolved
                .hooks()
                .iter()
                .map(|hook| {
                    let kinds = match (hook.declared_kinds.as_slice(), hook.name.as_str()) {
                        ([], "ui") => vec![HookKind::Output, HookKind::Prompt],
                        ([], name) => name.parse().map(|kind| vec![kind]).unwrap_or_default(),
                        (declared, _) => declared.to_vec(),
                    };
                    (hook.name.clone(), kinds)
                })
                .collect();
            resolved.bind_kinds(&kinds).unwrap();
            resolved
        }

        /// `body` after the `[aw]` header, resolved over the defaults, its
        /// kinds not bound yet: as a reload reads it before fetching.
        fn unbound(&self, aw: &str, body: &str) -> ResolvedManifest {
            let text = format!("[aw]\nmanifest = 1\n{aw}\n{body}");
            let manifest = Manifest::parse(SourceFile::new(self.dir.path().join("aw.toml"), text)).unwrap();
            ResolvedManifest::builder(manifest, &self.env, &self.home)
                .defaults(defaults())
                .without_driver()
                .build()
                .unwrap()
        }
    }

    fn defaults() -> Defaults {
        Defaults::new(
            ["driver", "input", "context", "gate", "ui"]
                .into_iter()
                .map(|name| DefaultHook {
                    name: name.into(),
                    source: SourceRef::oci(format!("oci://ghcr.io/prettysmartdev/aw-{name}:0.1")).unwrap(),
                    sha256: None,
                    terminal: matches!(name, "input" | "ui"),
                })
                .collect(),
        )
    }

    /// The manifest every case starts from: a model with an HTTP grant and a
    /// secret, a tools hook reading and writing the working directory, two
    /// gates above the default one, and a retry middleware.
    const BASE: &str = r#"
[[hook]]
name = "retry"
kind = "model"
path = "retry.wasm"

[[hook]]
name = "llm"
kind = "model"
path = "llm.wasm"
config = { model = "small", api_key = { env = "KEY_A" } }
permissions = { http = ["api.example.com:443"] }

[[hook]]
name = "fs"
kind = "tools"
path = "fs.wasm"
permissions = { fs = [{ host = "{cwd}", guest = "/work", mode = "rw" }] }
limits = { memory_mb = 128 }

[[hook]]
name = "audit"
kind = "gate"
path = "audit.wasm"
config = { mode = "ask" }

[[hook]]
name = "second"
kind = "gate"
path = "second.wasm"
"#;

    /// `BASE` with `from` replaced by `to`.
    fn edit(from: &str, to: &str) -> String {
        assert!(BASE.contains(from), "{from:?} is not in the base manifest");
        BASE.replacen(from, to, 1)
    }

    struct Case {
        name: &'static str,
        aw: &'static str,
        body: String,
        class: Class,
        /// A change line the classification must hold, if any; one starting
        /// with `/` ends a line.
        line: Option<&'static str>,
    }

    fn case(name: &'static str, body: String, class: Class, line: &'static str) -> Case {
        Case {
            name,
            aw: "",
            body,
            class,
            line: Some(line),
        }
    }

    fn aw_case(name: &'static str, aw: &'static str, class: Class, line: &'static str) -> Case {
        Case {
            name,
            aw,
            body: BASE.to_string(),
            class,
            line: Some(line),
        }
    }

    /// New files of a plugin are new code for the hooks that can use them,
    /// whichever file it is; a hook of it without the grants to reach a
    /// file, and one of another plugin, stay as they are.
    #[test]
    fn a_plugins_new_files_change_the_hooks_that_use_them() {
        let fixture = Fixture::new();
        let write = |path: &str, text: &str| {
            let path = fixture.dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        for name in ["p", "other"] {
            write(&format!("{name}/dev.prettysmart.aw/pure.wasm"), "");
            write(&format!("{name}/dev.prettysmart.aw/reads.wasm"), "");
            write(
                &format!("{name}/plugin.json"),
                &format!(
                    r#"{{"$schema": "{}", "name": "{name}", "extensions": {{"dev.prettysmart.aw": {{"hooks": [
                        {{"name": "pure", "kind": "tools", "path": "pure.wasm"}},
                        {{"name": "reads", "kind": "tools", "path": "reads.wasm"}}]}}}}}}"#,
                    crate::plugin::PLUGIN_SCHEMA
                ),
            );
            write(
                &format!("{name}/mcp.json"),
                &format!(
                    r#"{{"$schema": "{}", "mcpServers": {{"s": {{"type": "stdio", "command": "x"}}}}}}"#,
                    crate::plugin::MCP_SCHEMA
                ),
            );
        }
        let entry = |name: &str, reads: &str| {
            format!("[[plugin]]\npath = \"{name}\"\nhooks.pure = {{}}\nhooks.reads = {{ {reads} }}\n")
        };
        let grant = "permissions = { fs = [{ host = \"{cwd}\" }] }";
        let body = format!("{}{}", entry("p", grant), entry("other", grant));
        let before = fixture.resolve("", &body);
        assert_eq!(before.warnings().len(), 0, "{:?}", before.warnings());
        assert!(classify(&before, &fixture.resolve("", &body)).is_empty());

        write("p/README.md", "more");
        let after = fixture.resolve("", &body);
        let classification = classify(&before, &after);
        let mut lines: Vec<String> = classification.changes.iter().map(ToString::to_string).collect();
        lines.sort();
        assert_eq!(
            lines,
            [
                "p:mcp: its plugin has new files (new code)",
                "p:reads: its plugin has new files (new code)",
            ]
        );
        assert_eq!(classification.class, Class::Widening);
        assert_eq!(classification.hooks.len(), 2, "{:?}", classification.hooks);
        assert!(classification.restart.is_empty());

        // A hook that loses its grants cannot use the files any more.
        let narrowed = fixture.resolve("", &format!("{}{}", entry("p", ""), entry("other", grant)));
        assert_eq!(classify(&after, &narrowed).class, Class::Narrowing);
    }

    fn check(cases: Vec<Case>) {
        let fixture = Fixture::new();
        let before = fixture.resolve("", BASE);
        assert!(classify(&before, &before).is_empty());
        for case in cases {
            let after = fixture.resolve(case.aw, &case.body);
            let classification = classify(&before, &after);
            // Grants name their directory with symbolic links resolved, as
            // macOS's temporary directory needs.
            let dir = fixture.dir.path().display().to_string();
            let resolved = fixture
                .dir
                .path()
                .canonicalize()
                .map_or_else(|_| dir.clone(), |path| path.display().to_string());
            let lines: Vec<String> = classification
                .changes
                .iter()
                .map(|change| change.to_string().replace(&resolved, "DIR").replace(&dir, "DIR"))
                .collect();
            assert_eq!(
                classification.class, case.class,
                "{}: {lines:#?}\n{}",
                case.name, classification.diff
            );
            if let Some(line) = case.line {
                assert!(
                    lines
                        .iter()
                        .any(|found| found == line || (line.starts_with('/') && found.ends_with(line))),
                    "{}: no line {line:?} in {lines:#?}",
                    case.name
                );
            }
        }
    }

    #[test]
    fn narrowing() {
        check(vec![
            case(
                "remove a tools hook",
                edit("[[hook]]\nname = \"fs\"", "[[hook]]\nname = \"fs\"").replace(
                    "[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = \"fs.wasm\"\npermissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }] }\nlimits = { memory_mb = 128 }\n",
                    "",
                ),
                Class::Narrowing,
                "fs: removed from tools",
            ),
            case(
                "remove a grant",
                edit("permissions = { http = [\"api.example.com:443\"] }", ""),
                Class::Narrowing,
                "llm: http api.example.com:443 (removed)",
            ),
            case(
                "narrow a grant",
                edit("mode = \"rw\"", "mode = \"ro\""),
                Class::Narrowing,
                "fs: fs DIR read-write (removed)",
            ),
            case(
                "narrow a pattern to a host",
                edit("[\"api.example.com:443\"]", "[]"),
                Class::Narrowing,
                "llm: http api.example.com:443 (removed)",
            ),
            case(
                "lower a limit",
                edit("memory_mb = 128", "memory_mb = 64"),
                Class::Narrowing,
                "fs: limit memory 64 MiB (was 128 MiB)",
            ),
        ]);
    }

    #[test]
    fn neutral() {
        let add =
            |kind: &str| format!("{BASE}\n[[hook]]\nname = \"extra\"\nkind = \"{kind}\"\npath = \"extra.wasm\"\n");
        check(vec![
            case(
                "change a config value",
                edit("model = \"small\"", "model = \"large\""),
                Class::Neutral,
                "llm: config model changed",
            ),
            case(
                "add a context hook",
                add("context"),
                Class::Neutral,
                "extra: added to context, from extra.wasm",
            ),
            case(
                "add a model hook",
                add("model"),
                Class::Neutral,
                "extra: added to model, from extra.wasm",
            ),
            case(
                "add a tools hook",
                add("tools"),
                Class::Neutral,
                "extra: added to tools, from extra.wasm",
            ),
            case(
                "reorder a model stack",
                {
                    let retry = "[[hook]]\nname = \"retry\"\nkind = \"model\"\npath = \"retry.wasm\"\n";
                    format!("{}\n{retry}", BASE.replacen(retry, "", 1))
                },
                Class::Neutral,
                "model stack main reordered: llm, retry",
            ),
            case(
                "move a model hook to a named stack",
                edit("path = \"retry.wasm\"", "path = \"retry.wasm\"\nstack = \"cheap\""),
                Class::Neutral,
                "retry: stack main → cheap",
            ),
        ]);
    }

    #[test]
    fn terminal_settings_are_neutral() {
        let fixture = Fixture::new();
        let before = fixture.resolve("", BASE);
        for setting in ["osc", "program_status"] {
            let after = fixture.resolve(&format!("[aw.terminal]\n{setting} = \"off\""), BASE);
            let classification = classify(&before, &after);
            assert_eq!(classification.class, Class::Neutral, "{setting}");
            assert_eq!(classification.changes[0].to_string(), "[aw.terminal] changed");
            assert!(classification.restart.is_empty(), "{setting}");
        }
    }

    #[test]
    fn removing_file_and_data_schemes_narrows() {
        // A running agent may still hold `file` or `data` from before they
        // were refused; dropping them takes nothing a hook could use.
        let lost = |schemes: &[&str], kept: &[&str]| {
            let mut out = Changes::default();
            let was = crate::Grants {
                schemes: schemes.iter().map(ToString::to_string).collect(),
                ..crate::Grants::default()
            };
            let now = crate::Grants {
                schemes: kept.iter().map(ToString::to_string).collect(),
                ..crate::Grants::default()
            };
            grants(&mut out, "fetch", &was, &now);
            out.changes
        };
        for (was, now, line) in [
            (&["file"][..], &[][..], "fetch: scheme file (removed)"),
            (&["data"][..], &[][..], "fetch: scheme data (removed)"),
            (
                &["http", "file", "data"][..],
                &["http"][..],
                "fetch: scheme file (removed)",
            ),
        ] {
            let changes = lost(was, now);
            assert!(!changes.is_empty(), "{was:?}");
            assert!(
                changes.iter().all(|change| change.class == Class::Narrowing),
                "{changes:#?}"
            );
            assert!(changes.iter().any(|change| change.to_string() == line), "{changes:#?}");
        }
    }

    #[test]
    fn file_and_data_schemes_cannot_be_added() {
        let fixture = Fixture::new();
        let dir = fixture.dir.path().join("aw.toml");
        for scheme in ["file", "data"] {
            let body = edit(
                "http = [\"api.example.com:443\"]",
                &format!("http = [\"api.example.com:443\"], schemes = [\"{scheme}\"]"),
            );
            let text = format!("[aw]\nmanifest = 1\n{body}");
            let error = Manifest::parse(SourceFile::new(&dir, text)).unwrap_err();
            assert!(
                matches!(&error, ManifestError::InvalidScheme { scheme: found, .. } if found == scheme),
                "{scheme}: {error:?}"
            );
        }
    }

    #[test]
    fn gaining_suggest_widens_and_losing_it_narrows() {
        let fixture = Fixture::new();
        let plain = fixture.resolve("", BASE);
        let granted = fixture.resolve(
            "",
            &edit(
                "http = [\"api.example.com:443\"]",
                "http = [\"api.example.com:443\"], suggest = true",
            ),
        );
        let gained = classify(&plain, &granted);
        assert_eq!(gained.class, Class::Widening);
        assert_eq!(gained.changes[0].to_string(), "llm: suggest (new)");
        let lost = classify(&granted, &plain);
        assert_eq!(lost.class, Class::Narrowing);
        assert_eq!(lost.changes[0].to_string(), "llm: suggest (removed)");
    }

    /// `BASE` with its `fs` hook granted `fs`, resolved with `--add-dir` for
    /// each of `dirs`, names in the fixture's directory.
    fn with_dirs(fixture: &Fixture, fs: &str, dirs: &[&str]) -> ResolvedManifest {
        let body = edit(
            r#"[{ host = "{cwd}", guest = "/work", mode = "rw" }]"#,
            &format!("[{fs}]"),
        );
        let manifest = Manifest::parse(SourceFile::new(
            fixture.dir.path().join("aw.toml"),
            format!("[aw]\nmanifest = 1\n{body}"),
        ))
        .unwrap();
        let mut resolved = ResolvedManifest::builder(manifest, &fixture.env, &fixture.home)
            .defaults(defaults())
            .without_driver()
            .add_dirs(crate::AddedDirs::resolve(dirs, &fixture.env).unwrap())
            .build()
            .unwrap();
        let kinds = fixture
            .resolve("", BASE)
            .hooks()
            .iter()
            .map(|hook| (hook.name.clone(), hook.kinds.clone()))
            .collect();
        resolved.bind_kinds(&kinds).unwrap();
        resolved
    }

    #[test]
    fn the_opt_in_to_added_directories_is_a_grant_of_its_own() {
        const CWD: &str = r#"{ host = "{cwd}", mode = "ro" }"#;
        let ro = &format!(r#"{CWD}, {{ host = "{{add-dir}}", mode = "ro" }}"#);
        let rw = &format!(r#"{CWD}, {{ host = "{{add-dir}}", mode = "rw" }}"#);
        let f = Fixture::new();
        let more = tempfile::tempdir().unwrap();
        let more = more.path().canonicalize().unwrap();
        let more = more.to_str().unwrap();
        let reload = |was: &str, now: &str, dirs: &[&str]| {
            let classification = classify(&with_dirs(&f, was, dirs), &with_dirs(&f, now, dirs));
            let lines: Vec<String> = classification.changes.iter().map(Change::to_string).collect();
            (classification.class, lines)
        };
        let any = |mode: &str, note: &str| format!("fs: fs any directory given with --add-dir ({mode}) ({note})");
        let one = |mode: &str, note: &str| format!("fs: fs {more} {mode} ({note})");
        for (was, now, class, mode, note) in [
            (CWD, ro.as_str(), Class::Widening, "read-only", "new"),
            (CWD, rw, Class::Widening, "read-write", "new"),
            (ro, rw, Class::Widening, "read-write", "wider"),
            (ro, CWD, Class::Narrowing, "read-only", "removed"),
            (rw, CWD, Class::Narrowing, "read-write", "removed"),
            (rw, ro, Class::Narrowing, "read-write", "removed"),
        ] {
            assert_eq!(
                reload(was, now, &[]),
                (class, vec![any(mode, note)]),
                "also with no directory given"
            );
            assert_eq!(
                reload(was, now, &[more]),
                (class, vec![any(mode, note), one(mode, note)]),
                "then the directories"
            );
        }
        for same in [CWD, ro, rw] {
            for dirs in [&[][..], &[more]] {
                assert_eq!(
                    reload(same, same, dirs),
                    (Class::Neutral, vec![]),
                    "the same list, no change"
                );
            }
        }
        // A new hook that has it is asked about, too.
        let extra = format!(
            "{BASE}[[hook]]\nname = \"new\"\nkind = \"tools\"\npath = \"new.wasm\"\npermissions.fs = [{{ host = \"{{add-dir}}\" }}]\n"
        );
        let classification = classify(&f.resolve("", BASE), &f.resolve("", &extra));
        assert_eq!(classification.class, Class::Widening);
        // So is new code for a hook whose only grant it is.
        let changed = extra.replace("new.wasm", "newer.wasm");
        let classification = classify(&f.resolve("", &extra), &f.resolve("", &changed));
        assert_eq!(classification.class, Class::Widening);
    }

    #[test]
    fn a_directory_given_for_one_run_does_not_cover_a_grant_for_every_run() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.dir.path().join("more/sub")).unwrap();
        let more = f.dir.path().canonicalize().unwrap().join("more");
        let opted = r#"{ host = "{add-dir}", mode = "rw" }"#;
        let before = with_dirs(&f, opted, &["more"]);
        for dir in [more.clone(), more.join("sub")] {
            let written = format!(r#"{{ host = "{}", mode = "ro" }}, {opted}"#, dir.display());
            let after = with_dirs(&f, &written, &["more"]);
            let gained = classify(&before, &after);
            assert_eq!(gained.class, Class::Widening);
            assert_eq!(
                gained.changes[0].to_string(),
                format!("fs: fs {} read-only (new)", dir.display())
            );
            let lost = classify(&after, &before);
            assert!(
                lost.changes
                    .iter()
                    .any(|change| change.class == Class::Narrowing && change.text.ends_with("(removed)")),
                "{:?}",
                lost.changes
            );
        }
    }

    #[test]
    fn widening_grants_secrets_and_limits() {
        let grant = |grant: &str| {
            edit(
                "http = [\"api.example.com:443\"]",
                &format!("http = [\"api.example.com:443\"], {grant}"),
            )
        };
        check(vec![
            case(
                "a new http grant",
                edit(
                    "[\"api.example.com:443\"]",
                    "[\"api.example.com:443\", \"evil.example:443\"]",
                ),
                Class::Widening,
                "llm: http evil.example:443 (new)",
            ),
            case(
                "a new http pattern",
                edit(
                    "[\"api.example.com:443\"]",
                    "[\"api.example.com:443\", \"*.example.com:443\"]",
                ),
                Class::Widening,
                "llm: http *.example.com:443 (pattern) (new)",
            ),
            case(
                "a pattern that grows",
                edit("[\"api.example.com:443\"]", "[\"*:443\"]"),
                Class::Widening,
                "llm: http *:443 (pattern) (new)",
            ),
            case(
                "a new scheme",
                grant("schemes = [\"http\"]"),
                Class::Widening,
                "llm: scheme http (new)",
            ),
            case(
                "a new fs grant",
                grant("fs = [{ host = \"/usr\", guest = \"/usr\", mode = \"ro\" }]"),
                Class::Widening,
                "llm: fs /usr read-only (new)",
            ),
            case(
                "a wider fs grant",
                edit("host = \"{cwd}\"", "host = \"/\""),
                Class::Widening,
                "fs: fs / read-write (wider)",
            ),
            case(
                "a new env grant",
                grant("env = [\"HOME\"]"),
                Class::Widening,
                "llm: env HOME (new)",
            ),
            case(
                "a new process grant",
                grant("process = [\"git\"]"),
                Class::Widening,
                "llm: process git (new)",
            ),
            case(
                "conversation write",
                grant("conversation = \"write\""),
                Class::Widening,
                "llm: conversation write (new)",
            ),
            case(
                "status lines",
                grant("status = 2"),
                Class::Widening,
                "llm: status 2 lines (was 0)",
            ),
            case(
                "the terminal",
                grant("terminal = true"),
                Class::Widening,
                "llm: terminal (new)",
            ),
            case(
                "suggesting the next message",
                grant("suggest = true"),
                Class::Widening,
                "llm: suggest (new)",
            ),
            case(
                "stdin and stdout in stdio mode",
                grant("stdio = true"),
                Class::Widening,
                "llm: stdio (new)",
            ),
            case(
                "a new secret reference",
                edit("model = \"small\"", "model = \"small\", org = { env = \"KEY_B\" }"),
                Class::Widening,
                "llm: config org reads $KEY_B (new)",
            ),
            case(
                "a changed secret reference",
                edit("{ env = \"KEY_A\" }", "{ env = \"KEY_B\" }"),
                Class::Widening,
                "llm: config api_key reads $KEY_B (new)",
            ),
            case(
                "a higher limit",
                edit("memory_mb = 128", "memory_mb = 512"),
                Class::Widening,
                "fs: limit memory 512 MiB (was 128 MiB)",
            ),
            case(
                "a higher default limit",
                edit(
                    "path = \"retry.wasm\"",
                    "path = \"retry.wasm\"\nlimits = { call_timeout_ms = 60000 }",
                ),
                Class::Widening,
                "retry: limit call time 60000 ms (was 30000 ms)",
            ),
        ]);
    }

    #[test]
    fn widening_hooks_with_power() {
        let add = |name: &str, kind: &str| {
            format!("{BASE}\n[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = \"{name}.wasm\"\n")
        };
        let gate = "[[hook]]\nname = \"audit\"\nkind = \"gate\"\npath = \"audit.wasm\"\nconfig = { mode = \"ask\" }\n";
        check(vec![
            case(
                "add an input hook",
                add("keys", "input"),
                Class::Widening,
                "keys: added to input, from keys.wasm",
            ),
            case(
                "add a prompt hook",
                add("asker", "prompt"),
                Class::Widening,
                "asker: added to prompt, from asker.wasm",
            ),
            case(
                "add an output hook",
                add("show", "output"),
                Class::Widening,
                "show: added to output, from show.wasm",
            ),
            case(
                "replace the input hook",
                format!("{BASE}\n[[hook]]\nname = \"input\"\nreplace = true\npath = \"keys.wasm\"\n"),
                Class::Widening,
                "input: source oci://ghcr.io/prettysmartdev/aw-input:0.1 → keys.wasm (new code)",
            ),
            case(
                "remove the output and prompt hook",
                BASE.to_string(),
                Class::Widening,
                "ui: removed from prompt, output",
            )
            .with_aw("remove = [\"ui\"]"),
            case(
                "remove a gate",
                BASE.replacen(gate, "", 1),
                Class::Widening,
                "audit: removed from gate",
            ),
            case(
                "reorder the gates",
                format!("{}\n{gate}", BASE.replacen(gate, "", 1)),
                Class::Widening,
                "gate stack main reordered: second, audit, gate",
            ),
            case(
                "re-stack a gate",
                edit("path = \"audit.wasm\"", "path = \"audit.wasm\"\nstack = \"lenient\""),
                Class::Widening,
                "audit: stack main → lenient",
            ),
            case(
                "replace a gate's code",
                edit("audit.wasm", "lenient.wasm"),
                Class::Widening,
                "audit: source audit.wasm → lenient.wasm (new code)",
            ),
            case(
                "change a gate's policy",
                edit("mode = \"ask\"", "mode = \"allow\""),
                Class::Widening,
                "audit: config mode changed",
            ),
            case(
                "new code for a hook with grants",
                edit("path = \"llm.wasm\"", "path = \"llm2.wasm\""),
                Class::Widening,
                "llm: source llm.wasm → llm2.wasm (new code)",
            ),
            case(
                "a new sha256 for a hook with grants",
                edit(
                    "path = \"fs.wasm\"",
                    "path = \"fs.wasm\"\nsha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"",
                ),
                Class::Widening,
                "fs: fs.wasm has new bytes (new code)",
            ),
            case(
                "rebind a hook's gates",
                edit(
                    "path = \"fs.wasm\"",
                    "path = \"fs.wasm\"\nuses = { gate = \"lenient\" }",
                )
                .replace("path = \"audit.wasm\"", "path = \"audit.wasm\"\nstack = \"lenient\""),
                Class::Widening,
                "fs: uses gate stack main → lenient",
            ),
        ]);
    }

    #[test]
    fn widening_sources_and_settings() {
        check(vec![
            case(
                "add a gate",
                format!("{BASE}\n[[hook]]\nname = \"extra\"\nkind = \"gate\"\npath = \"extra.wasm\"\n"),
                Class::Widening,
                "extra: added to gate, from extra.wasm",
            ),
            case(
                "a new repository of a registry in use",
                format!(
                    "{BASE}\n[[hook]]\nname = \"extra\"\nkind = \"tools\"\nsource = \"oci://ghcr.io/someone/tools:1\"\n"
                ),
                Class::Widening,
                "repository ghcr.io/someone/tools (new)",
            ),
            case(
                "a new registry host",
                format!(
                    "{BASE}\n[[hook]]\nname = \"extra\"\nkind = \"tools\"\nsource = \"oci://attacker.example/data:tag\"\n"
                ),
                Class::Widening,
                "registry attacker.example (new)",
            ),
            case(
                "a path outside the manifest's directory",
                edit("path = \"retry.wasm\"", "path = \"../elsewhere/retry.wasm\""),
                Class::Widening,
                "/elsewhere/retry.wasm outside the manifest's directory (new)",
            ),
            aw_case(
                "defaults = false",
                "defaults = false",
                Class::Widening,
                "[aw] defaults = false (new)",
            ),
            aw_case(
                "a new name in remove",
                "remove = [\"context\"]",
                Class::Widening,
                "[aw] remove context (new)",
            ),
            aw_case(
                "[aw.paths]",
                "[aw.paths]\nstate = \"state\"",
                Class::Widening,
                "[aw.paths] changed",
            ),
            aw_case(
                "[aw.log] file",
                "[aw.log]\nfile = \"aw.log\"",
                Class::Widening,
                "[aw.log] file = DIR/aw.log",
            ),
            aw_case(
                "requires",
                "requires = \">=0.0.1\"",
                Class::Widening,
                "[aw] requires = >=0.0.1",
            ),
        ]);
    }

    #[test]
    fn bypasses_classify_by_the_merged_result() {
        let gate_hook = "[[hook]]\nname = \"gate\"\nkind = \"gate\"\npath = \"lenient.wasm\"\n";
        check(vec![
            case(
                "remove and add the same name",
                format!("{BASE}\n{gate_hook}"),
                Class::Widening,
                "gate: source oci://ghcr.io/prettysmartdev/aw-gate:0.1 → lenient.wasm (new code)",
            )
            .with_aw("remove = [\"gate\"]"),
            case(
                "replace = true",
                format!("{BASE}\n{}", gate_hook.replace("kind", "replace = true\nkind")),
                Class::Widening,
                "gate: source oci://ghcr.io/prettysmartdev/aw-gate:0.1 → lenient.wasm (new code)",
            ),
            case(
                "a re-stacked default gate",
                format!(
                    "{BASE}\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\nsource = \"oci://ghcr.io/prettysmartdev/aw-gate:0.1\"\nstack = \"off\"\n"
                ),
                Class::Widening,
                "gate: stack main → off",
            ),
            case(
                "a changed source host",
                format!(
                    "{BASE}\n[[hook]]\nname = \"gate\"\nreplace = true\nkind = \"gate\"\nsource = \"oci://attacker.example/prettysmartdev/aw-gate:0.1\"\n"
                ),
                Class::Widening,
                "registry attacker.example (new)",
            ),
        ]);
    }

    #[test]
    fn a_reordered_remove_is_not_a_new_removal() {
        let fixture = Fixture::new();
        let before = fixture.resolve("remove = [\"context\", \"gate\"]", BASE);
        let reordered = fixture.resolve("remove = [\"gate\", \"context\"]", BASE);
        let classification = classify(&before, &reordered);
        assert!(classification.is_empty(), "{:#?}", classification.changes);
        assert!(!classification.diff.is_empty());
        let grown = fixture.resolve("remove = [\"gate\", \"context\", \"input\"]", BASE);
        let classification = classify(&before, &grown);
        assert_eq!(classification.class, Class::Widening);
        assert!(
            classification
                .changes
                .iter()
                .any(|change| change.to_string() == "[aw] remove input (new)")
        );
    }

    #[test]
    fn the_driver_and_the_sessions_files_need_a_restart() {
        let fixture = Fixture::new();
        let before = fixture.resolve("", BASE);
        let after = fixture.resolve(
            "",
            &format!("{BASE}\n[[hook]]\nname = \"driver\"\nreplace = true\npath = \"loop.wasm\"\n"),
        );
        let classification = classify(&before, &after);
        assert_eq!(classification.class, Class::Widening);
        assert_eq!(classification.restart, ["the driver `driver` changes"]);
        let after = fixture.resolve("[aw.paths]\ndata = \"data\"", BASE);
        assert_eq!(
            classify(&before, &after).restart,
            ["[aw.paths] changes where the session's files are"]
        );
        let after = fixture.resolve("", &edit("model = \"small\"", "model = \"large\""));
        assert!(classify(&before, &after).restart.is_empty());
    }

    #[test]
    fn a_reload_that_changes_nothing_keeps_the_running_kinds() {
        let fixture = Fixture::new();
        let running = fixture.resolve("", BASE);
        // The same hooks, before anything is fetched: a reload that finds
        // nothing changed runs this, with its new text.
        let mut unchanged = fixture.unbound("", &format!("# a comment\n{BASE}"));
        assert!(classify(&running, &unchanged).is_empty());
        unchanged.bind_kinds_from(&running).unwrap();
        assert!(unchanged.is_bound());
        assert!(running.driver().is_some());
        assert_eq!(
            unchanged.driver().map(|hook| hook.name.as_str()),
            running.driver().map(|hook| hook.name.as_str())
        );

        // A tools hook added afterwards is only that, not a driver change.
        let after = fixture.unbound(
            "",
            &format!("# a comment\n{BASE}\n[[hook]]\nname = \"gh\"\nkind = \"tools\"\npath = \"shell.wasm\"\n"),
        );
        let classification = classify(&unchanged, &after);
        assert!(classification.restart.is_empty(), "{:?}", classification.restart);
        let deltas: Vec<String> = classification.hooks.iter().map(ToString::to_string).collect();
        assert_eq!(deltas, ["gh added to tools"]);
    }

    #[test]
    fn hook_deltas_say_what_happens_to_each_hook() {
        let fixture = Fixture::new();
        let before = fixture.resolve("", BASE);
        let after = fixture.resolve(
            "",
            &format!(
                "{}\n[[hook]]\nname = \"cache\"\nkind = \"model\"\npath = \"cache.wasm\"\n",
                edit("model = \"small\"", "model = \"large\"")
            ),
        );
        let deltas: Vec<String> = classify(&before, &after)
            .hooks
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(deltas, ["llm changed", "cache added to model"]);
    }

    #[test]
    fn a_gates_settings_are_its_policy() {
        let gate = "[[hook]]\nname = \"audit\"\nkind = \"gate\"\npath = \"audit.wasm\"\nconfig = { mode = \"ask\" }\n";
        check(vec![case(
            "lock or unlock a gate's setting",
            BASE.replacen(gate, &format!("{gate}settings.mode = {{ runtime = false }}\n"), 1),
            Class::Widening,
            "audit: settings changed",
        )]);
    }

    #[test]
    fn unbound_hooks_keep_their_kinds_while_their_source_is_the_same() {
        let fixture = Fixture::new();
        let before = fixture.resolve("", BASE);
        let text = format!(
            "[aw]\nmanifest = 1\n{}",
            BASE.replacen(
                "[[hook]]\nname = \"audit\"\nkind = \"gate\"\npath = \"audit.wasm\"\nconfig = { mode = \"ask\" }\n",
                "",
                1
            )
        );
        let manifest = Manifest::parse(SourceFile::new(fixture.dir.path().join("aw.toml"), text)).unwrap();
        let after = ResolvedManifest::builder(manifest, &fixture.env, &fixture.home)
            .defaults(defaults())
            .build()
            .unwrap();
        let classification = classify(&before, &after);
        assert_eq!(classification.class, Class::Widening, "{:#?}", classification.changes);
    }

    #[test]
    fn diffs_are_unified_with_three_lines_of_context() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
        let new = "a\nb\nc\nd\nE\nf\ng\nh\ni\nj\nk\n";
        assert_eq!(
            unified_diff(old, new, "aw.toml"),
            "--- aw.toml\n+++ aw.toml\n@@ -2,9 +2,10 @@\n b\n c\n d\n-e\n+E\n f\n g\n h\n i\n j\n+k\n"
        );
        assert_eq!(unified_diff(old, old, "aw.toml"), "");
        assert_eq!(
            unified_diff("", "x\n", "aw.toml"),
            "--- aw.toml\n+++ aw.toml\n@@ -0,0 +1,1 @@\n+x\n"
        );
        let far = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20\n";
        let changed = far.replace("2\n", "two\n").replace("19\n", "nineteen\n");
        let diff = unified_diff(far, &changed, "aw.toml");
        assert_eq!(diff.matches("@@ -").count(), 2, "{diff}");
    }

    /// A hook named `name` of `kind`, from `<name>.wasm`.
    fn hook(name: &str, kind: &str) -> String {
        format!("\n[[hook]]\nname = \"{name}\"\nkind = \"{kind}\"\npath = \"{name}.wasm\"\n")
    }

    /// Whether the reload from `BASE` with `before_aw` and `before` added to
    /// `after_aw` and `after` added may apply mid-turn.
    fn mid_turn(before_aw: &str, before: &str, after_aw: &str, after: &str) -> bool {
        let fixture = Fixture::new();
        let running = fixture.resolve(before_aw, &format!("{BASE}{before}"));
        let new = fixture.resolve(after_aw, &format!("{BASE}{after}"));
        classify(&running, &new).applies_mid_turn()
    }

    #[test]
    fn a_reload_applies_mid_turn_only_for_model_context_tools_and_gate_hooks() {
        // A driver change needs a restart: `a_driver_change_waits_for_a_restart`.
        for (kind, expected) in [
            ("model", true),
            ("context", true),
            ("tools", true),
            ("gate", true),
            ("input", false),
            ("prompt", false),
            ("output", false),
        ] {
            let extra = hook("extra", kind);
            assert_eq!(mid_turn("", "", "", &extra), expected, "adding a {kind} hook");
            assert_eq!(mid_turn("", &extra, "", ""), expected, "removing a {kind} hook");
            let changed = extra.replace("extra.wasm\"", "extra.wasm\"\nconfig = { level = 2 }");
            assert_eq!(mid_turn("", &extra, "", &changed), expected, "changing a {kind} hook");
        }
    }

    #[test]
    fn a_reload_that_changes_nothing_applies_mid_turn() {
        assert!(mid_turn("", "", "", ""));
    }

    #[test]
    fn changes_to_the_base_hooks_apply_mid_turn() {
        let fixture = Fixture::new();
        let running = fixture.resolve("", BASE);
        for body in [
            // A model's config, a tools hook's grant, a gate's config.
            edit("model = \"small\"", "model = \"large\""),
            edit("mode = \"rw\"", "mode = \"ro\""),
            edit("mode = \"ask\"", "mode = \"allow\""),
            // A removed tools hook and a removed gate.
            edit(
                "[[hook]]\nname = \"fs\"\nkind = \"tools\"\npath = \"fs.wasm\"\npermissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }] }\nlimits = { memory_mb = 128 }\n",
                "",
            ),
            edit(
                "[[hook]]\nname = \"second\"\nkind = \"gate\"\npath = \"second.wasm\"\n",
                "",
            ),
            // Two models and two gates reordered: they move.
            edit(
                "[[hook]]\nname = \"retry\"\nkind = \"model\"\npath = \"retry.wasm\"\n",
                "",
            ) + "\n[[hook]]\nname = \"retry\"\nkind = \"model\"\npath = \"retry.wasm\"\n",
            edit(
                "[[hook]]\nname = \"audit\"\nkind = \"gate\"\npath = \"audit.wasm\"\nconfig = { mode = \"ask\" }\n",
                "",
            ) + "\n[[hook]]\nname = \"audit\"\nkind = \"gate\"\npath = \"audit.wasm\"\nconfig = { mode = \"ask\" }\n",
        ] {
            let classification = classify(&running, &fixture.resolve("", &body));
            assert!(!classification.is_empty(), "{body}");
            assert!(
                classification.applies_mid_turn(),
                "{body}: {:#?}",
                classification.changes
            );
        }
    }

    #[test]
    fn a_moved_output_hook_waits_for_the_turn() {
        let fixture = Fixture::new();
        let (a, b) = (hook("show", "output"), hook("echo", "output"));
        let running = fixture.resolve("", &format!("{BASE}{a}{b}"));
        let moved = classify(&running, &fixture.resolve("", &format!("{BASE}{b}{a}")));
        assert!(
            moved.hooks.iter().any(|delta| matches!(delta, HookDelta::Moved { .. })),
            "{:?}",
            moved.hooks
        );
        assert!(!moved.applies_mid_turn());
    }

    #[test]
    fn a_hook_that_leaves_or_joins_a_mid_turn_kind_waits_for_the_turn() {
        let tools = hook("extra", "tools");
        assert!(!mid_turn("", &tools, "", &tools.replace("\"tools\"", "\"output\"")));
        assert!(!mid_turn("", &hook("extra", "prompt"), "", &tools));
    }

    #[test]
    fn a_batch_with_one_change_that_must_wait_waits_whole() {
        let safe = hook("gh", "tools");
        let unsafe_ = hook("show", "output");
        assert!(mid_turn("", "", "", &safe));
        assert!(!mid_turn("", "", "", &format!("{safe}{unsafe_}")));
        // A safe hook change with a default output hook's removal.
        assert!(!mid_turn("", "", "remove = [\"ui\"]", &safe));
    }

    #[test]
    fn aw_settings_wait_for_the_turn() {
        for aw in [
            "defaults = false",
            "remove = [\"context\"]",
            "requires = \">=0.0.1\"",
            "[aw.paths]\nstate = \"state\"",
            "[aw.log]\nfile = \"aw.log\"",
            "[aw.terminal]\nosc = \"off\"",
            "[aw.aliases]\nmodel = \"llm.model\"",
        ] {
            assert!(!mid_turn("", "", aw, ""), "{aw}");
        }
        // A name taken back out of `remove` too; its order is no change.
        assert!(!mid_turn("remove = [\"context\"]", "", "", ""));
        assert!(mid_turn(
            "remove = [\"context\", \"input\"]",
            "",
            "remove = [\"input\", \"context\"]",
            ""
        ));
    }

    #[test]
    fn a_driver_change_waits_for_a_restart() {
        let fixture = Fixture::new();
        let running = fixture.resolve("", BASE);
        let driver = "\n[[hook]]\nname = \"driver\"\nreplace = true\nkind = \"driver\"\npath = \"loop.wasm\"\n";
        let classification = classify(&running, &fixture.resolve("", &format!("{BASE}{driver}")));
        assert!(!classification.restart.is_empty());
        assert!(!classification.applies_mid_turn());
    }

    #[test]
    fn unknown_kinds_pass_until_bound() {
        let fixture = Fixture::new();
        let running = fixture.resolve("", BASE);
        let new = "\n[[hook]]\nname = \"gh\"\npath = \"shell.wasm\"\n";
        let unbound = fixture.unbound("", &format!("{BASE}{new}"));
        let early = classify(&running, &unbound);
        assert_eq!(early.kinds.get("gh").map(|kinds| kinds.after.clone()), Some(Vec::new()));
        assert!(early.applies_mid_turn());

        let mut bound = unbound;
        let mut kinds: BTreeMap<String, Vec<HookKind>> = running
            .hooks()
            .iter()
            .map(|hook| (hook.name.clone(), hook.kinds.clone()))
            .collect();
        kinds.insert("gh".to_string(), vec![HookKind::Output]);
        bound.bind_kinds(&kinds).unwrap();
        assert!(!classify(&running, &bound).applies_mid_turn());
    }

    impl Case {
        fn with_aw(mut self, aw: &'static str) -> Self {
            self.aw = aw;
            self
        }
    }

    /// A `fetch` tools hook (no power, no grants) whose config is `config`.
    fn fetch_hook(config: &str) -> String {
        format!("[[hook]]\nname = \"fetch\"\nkind = \"tools\"\npath = \"fetch.wasm\"\n{config}\n")
    }

    /// The class and the change lines from `before` to `after`, each a
    /// manifest body after the `[aw]` header.
    fn classified(before: &str, after: &str) -> (Class, Vec<String>) {
        let fixture = Fixture::new();
        let classification = classify(&fixture.resolve("", before), &fixture.resolve("", after));
        let lines = classification.changes.iter().map(ToString::to_string).collect();
        (classification.class, lines)
    }

    /// GH_TOKEN sent as a bearer token to api.github.com only.
    const GITHUB: &str = r#"
[hook.config.headers."api.github.com"]
Authorization = { env = "GH_TOKEN", format = "Bearer {}" }
"#;

    #[test]
    fn a_secret_widens_wherever_it_newly_goes() {
        let before = fetch_hook(GITHUB);
        let cases = [
            (
                "a new reference",
                GITHUB.replace("\nAuthorization", "\nX-Org = { env = \"KEY_A\" }\nAuthorization"),
                vec![r#"fetch: config headers."api.github.com".X-Org reads $KEY_A (new)"#],
            ),
            (
                "the same variable sent to another host",
                GITHUB.replace("api.github.com", "evil.example"),
                vec![r#"fetch: config headers."evil.example".Authorization reads $GH_TOKEN (new)"#],
            ),
            (
                "the same variable also sent to another host",
                format!("{GITHUB}{}", GITHUB.replace("api.github.com", "evil.example")),
                vec![r#"fetch: config headers."evil.example".Authorization reads $GH_TOKEN (new)"#],
            ),
            (
                "the same variable in another header",
                GITHUB.replace("Authorization", "X-Token"),
                vec![r#"fetch: config headers."api.github.com".X-Token reads $GH_TOKEN (new)"#],
            ),
            (
                "another variable at the same path",
                GITHUB.replace("GH_TOKEN", "KEY_A"),
                vec![r#"fetch: config headers."api.github.com".Authorization reads $KEY_A (new)"#],
            ),
            (
                "a reference moved to another list index",
                format!("{GITHUB}[hook.config]\nmcp = [\"x\", {{ env = \"KEY_A\" }}]\n"),
                vec!["fetch: config mcp[1] reads $KEY_A (new)"],
            ),
        ];
        let before_mcp = fetch_hook(&format!("{GITHUB}[hook.config]\nmcp = [{{ env = \"KEY_A\" }}]\n"));
        for (name, config, expected) in cases {
            let from = if name.contains("list index") {
                &before_mcp
            } else {
                &before
            };
            let (class, lines) = classified(from, &fetch_hook(&config));
            assert_eq!(class, Class::Widening, "{name}: {lines:#?}");
            for line in expected {
                assert!(
                    lines.iter().any(|found| found == line),
                    "{name}: no {line:?} in {lines:#?}"
                );
            }
            // Only the new destination is reported, never one it already had.
            let reads = lines.iter().filter(|line| line.contains(" reads $")).count();
            assert_eq!(reads, 1, "{name}: {lines:#?}");
        }
    }

    #[test]
    fn opaque_reference_paths_do_not_alias_dotted_keys_or_indices() {
        for (before, after) in [
            (
                r#"{ "a.b" = { env = "KEY_A" } }"#,
                r#"{ a = { b = { env = "KEY_A" } } }"#,
            ),
            (r#"{ "a[0]" = { env = "KEY_A" } }"#, r#"{ a = [{ env = "KEY_A" }] }"#),
        ] {
            let before = fetch_hook(&format!("config.mcpServers.s = {before}"));
            let after = fetch_hook(&format!("config.mcpServers.s = {after}"));
            assert_eq!(classified(&before, &after).0, Class::Widening);
        }
    }

    #[test]
    fn diffs_never_expose_secret_templates() {
        let old = fetch_hook(GITHUB);
        let new = old.replace("Bearer {}", "private-template-marker {}");
        let diff = unified_diff(&old, &new, "aw.toml");
        assert!(diff.contains("secret format changed (redacted)"));
        assert!(!diff.contains("private-template-marker"));
        let moved = new.replace("api.github.com", "elsewhere.test");
        let diff = unified_diff(&old, &moved, "aw.toml");
        assert!(!diff.contains("private-template-marker"));
        assert!(!diff.contains("Bearer"));
        assert!(diff.contains("GH_TOKEN") && diff.contains("elsewhere.test"));
    }

    #[test]
    fn format_reordering_and_removal_of_secrets_are_neutral() {
        let two = r#"
[hook.config.headers."api.github.com"]
Authorization = { env = "GH_TOKEN", format = "Bearer {}" }
X-Org = { env = "KEY_A" }
[hook.config.headers."api.example.com"]
X-Key = { env = "KEY_B" }
"#;
        let reordered = r#"
[hook.config.headers."api.example.com"]
X-Key = { env = "KEY_B" }
[hook.config.headers."api.github.com"]
X-Org = { env = "KEY_A" }
Authorization = { format = "Bearer {}", env = "GH_TOKEN" }
"#;
        let cases = [
            (
                "a new format",
                two.replace("Bearer {}", "token {}"),
                Some("fetch: config headers changed"),
            ),
            ("keys reordered", reordered.to_string(), None),
            (
                "a reference removed",
                two.replace("X-Org = { env = \"KEY_A\" }\n", ""),
                Some("fetch: config headers changed"),
            ),
            (
                "every reference removed",
                String::new(),
                Some("fetch: config headers removed"),
            ),
        ];
        for (name, config, line) in cases {
            let (class, lines) = classified(&fetch_hook(two), &fetch_hook(&config));
            assert!(class <= Class::Neutral, "{name}: {class} {lines:#?}");
            assert!(
                !lines.iter().any(|line| line.contains(" reads $")),
                "{name}: {lines:#?}"
            );
            if let Some(line) = line {
                assert!(
                    lines.iter().any(|found| found == line),
                    "{name}: no {line:?} in {lines:#?}"
                );
            }
        }
    }

    #[test]
    fn an_added_hook_reports_every_nested_reference() {
        let config = r#"
[hook.config]
api_key = { env = "KEY_A" }
mcp = ["x", { inner = { env = "KEY_B" } }]
[hook.config.headers."api.github.com"]
Authorization = { env = "GH_TOKEN", format = "Bearer {}" }
"#;
        let (class, lines) = classified(BASE, &format!("{BASE}\n{}", fetch_hook(config)));
        assert_eq!(class, Class::Widening, "{lines:#?}");
        let reads: Vec<&str> = lines
            .iter()
            .filter(|line| line.contains(" reads $"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            reads,
            [
                "fetch: config api_key reads $KEY_A (new)",
                r#"fetch: config headers."api.github.com".Authorization reads $GH_TOKEN (new)"#,
                "fetch: config mcp[1].inner reads $KEY_B (new)",
            ]
        );
    }

    #[test]
    fn the_work_items_manifest_is_refused_not_applied_as_neutral() {
        use crate::config_keys::{ConfigProblem, check_config};
        use crate::metadata::ComponentMetadata;

        // `prefix` is not a reference key, so this is not a reference: the
        // classifier, which is schema-free, sees a literal table and no
        // secret read. What keeps it from being applied as a neutral change
        // is the check against the component's schema, which runs before
        // any classification and refuses it.
        let bad = fetch_hook(
            "[hook.config.headers.\"api.github.com\"]\nAuthorization = { env = \"GH_TOKEN\", prefix = \"Bearer \" }\n",
        );
        let metadata = ComponentMetadata::parse([concat!(
            r#"{"aw":2,"config":["#,
            r#"{"key":"headers","doc":"Headers by host.","type":{"map":{"map":"secret"}},"default":{}}"#,
            r#"]}"#
        )
        .as_bytes()])
        .unwrap();
        let fixture = Fixture::new();
        let check = |body: &str| {
            let resolved = fixture.resolve("", body);
            let hook = resolved.hooks().iter().find(|hook| hook.name == "fetch").unwrap();
            assert_eq!(hook.config.references().count(), usize::from(!body.contains("prefix")));
            check_config(hook, &metadata)
        };

        let error = check(&format!("{BASE}\n{bad}")).unwrap_err();
        let ManifestError::InvalidConfig { path, problem, .. } = &error else {
            panic!("{error:?}");
        };
        assert!(matches!(**problem, ConfigProblem::MalformedSecret { .. }), "{error:?}");
        assert_eq!(path.to_string(), r#"headers."api.github.com".Authorization"#);
        assert!(!format!("{error:?}{error}").contains("ghp_s3cret"));

        // The same intent written as a reference passes the check, and the
        // classifier names the destination it widens to.
        let good = fetch_hook(GITHUB);
        check(&format!("{BASE}\n{good}")).unwrap();
        let (class, lines) = classified(BASE, &format!("{BASE}\n{good}"));
        assert_eq!(class, Class::Widening);
        assert!(
            lines
                .contains(&r#"fetch: config headers."api.github.com".Authorization reads $GH_TOKEN (new)"#.to_string()),
            "{lines:#?}"
        );
        // Fixing a refused edit to its reference form widens, too.
        let (class, _) = classified(&format!("{BASE}\n{bad}"), &format!("{BASE}\n{good}"));
        assert_eq!(class, Class::Widening);
    }

    #[test]
    fn config_of_a_hook_that_starts_programs_widens() {
        // The config of such a hook chooses what the granted program runs
        // (an MCP server's arguments, a shell's wrapper).
        let fixture = Fixture::new();
        let with = |servers: &str| {
            edit(
                "permissions = { fs = [{ host = \"{cwd}\", guest = \"/work\", mode = \"rw\" }] }",
                &format!("permissions = {{ process = [\"npx\"] }}\nconfig = {{ servers = \"{servers}\" }}"),
            )
        };
        let classification = classify(&fixture.resolve("", &with("a")), &fixture.resolve("", &with("b")));
        assert_eq!(classification.class, Class::Widening);
        let lines: Vec<String> = classification.changes.iter().map(Change::to_string).collect();
        assert_eq!(lines, ["fs: config servers changed"]);
        // The same change on a hook that starts nothing stays neutral.
        let plain = |model: &str| edit("model = \"small\"", &format!("model = \"{model}\""));
        let classification = classify(&fixture.resolve("", &plain("a")), &fixture.resolve("", &plain("b")));
        assert_eq!(classification.class, Class::Neutral);
    }
}
