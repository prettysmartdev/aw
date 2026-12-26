//! Where hooks stand in their stacks, against where their components ask to
//! stand (`outermost` in `aw:metadata`).

use crate::manifest::{HookKind, StackName};
use crate::metadata::ComponentMetadata;
use crate::resolve::{HookOrigin, ResolvedHook, ResolvedManifest};

/// A hook whose component asks to stand above every other hook of a stack
/// it does not stand on top of. Nothing is wrong with the manifest: the hook
/// only misses the calls the hooks above it make or answer themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misplaced {
    /// The hook.
    pub hook: String,
    /// The kind of the stack.
    pub kind: HookKind,
    /// The stack of that kind.
    pub stack: StackName,
    /// The topmost hook of the stack.
    pub top: String,
    /// The other hooks between it and the misplaced one, from the top.
    pub others: Vec<String>,
    /// Whether the hook stands where its `[[hook]]` entry is written, so
    /// moving the entry moves it. A default hook, a plugin's and one that
    /// replaces a hook of a layer below keep the place of that layer.
    pub movable: bool,
}

impl ResolvedManifest {
    /// Each hook that asks, in its component's metadata as `metadata` gives
    /// it, to stand on top of a stack another hook stands on top of: one for
    /// each such stack, in stack order. Only kinds the hook joins count, so
    /// the manifest's kinds must be bound.
    pub fn misplaced<'a>(&self, metadata: impl Fn(&str) -> Option<&'a ComponentMetadata>) -> Vec<Misplaced> {
        self.hooks()
            .iter()
            .filter_map(|hook| Some((hook, metadata(&hook.name)?)))
            .flat_map(|(hook, metadata)| {
                metadata
                    .outermost
                    .iter()
                    .filter(|kind| hook.joins(**kind))
                    .filter_map(|kind| self.misplaced_in(hook, *kind))
            })
            .collect()
    }

    /// `hook`, when another hook stands above it in its stack of `kind`.
    fn misplaced_in(&self, hook: &ResolvedHook, kind: HookKind) -> Option<Misplaced> {
        let mut above = self
            .stack(kind, &hook.stack)
            .take_while(|other| other.name != hook.name)
            .map(|other| other.name.clone());
        Some(Misplaced {
            top: above.next()?,
            others: above.collect(),
            hook: hook.name.clone(),
            kind,
            stack: hook.stack.clone(),
            movable: matches!(hook.origin, HookOrigin::Manifest(_)) && !hook.replaces,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;
    use crate::manifest::{Manifest, SourceRef};
    use crate::source::SourceFile;
    use crate::{AwHome, DefaultHook, Defaults, ProcessEnv};

    /// Every misplaced hook of a manifest of `entries` over a default
    /// `context` hook, as `hook kind/stack: top, others`, with `(fixed)` for
    /// one no entry moves. Each hook exports `exports` unless its `kind`
    /// narrows it, and the hooks named `watch…` ask to be outermost in the
    /// kinds `asks`.
    fn misplaced(entries: &str, exports: &[HookKind], asks: &[HookKind]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let env = ProcessEnv::new(dir.path()).with_var("AW_HOME", dir.path().join("home").to_string_lossy());
        let home = AwHome::resolve(&env).unwrap();
        let text = format!("[aw]\nmanifest = 1\n{entries}");
        let manifest = Manifest::parse(SourceFile::new(dir.path().join("aw.toml"), text)).unwrap();
        let mut resolved = ResolvedManifest::builder(manifest, &env, &home)
            .defaults(Defaults::new(vec![DefaultHook {
                name: "watch-default".into(),
                source: SourceRef::path("/defaults/context.wasm", Path::new("/")),
                sha256: None,
                terminal: false,
            }]))
            .without_driver()
            .build()
            .unwrap();
        let kinds: BTreeMap<_, _> = resolved
            .hooks()
            .iter()
            .map(|hook| {
                let kinds = match hook.declared_kinds.as_slice() {
                    [] if hook.name == "watch-default" => vec![HookKind::Context],
                    [] => exports.to_vec(),
                    declared => declared.to_vec(),
                };
                (hook.name.clone(), kinds)
            })
            .collect();
        resolved.bind_kinds(&kinds).unwrap();
        let declared = ComponentMetadata {
            outermost: asks.to_vec(),
            ..ComponentMetadata::default()
        };
        resolved
            .misplaced(|name| name.starts_with("watch").then_some(&declared))
            .into_iter()
            .map(|found| {
                let above = [vec![found.top], found.others].concat().join(", ");
                let fixed = if found.movable { "" } else { " (fixed)" };
                format!("{} {}/{}: {above}{fixed}", found.hook, found.kind, found.stack)
            })
            .collect()
    }

    fn entry(name: &str, extra: &str) -> String {
        format!("[[hook]]\nname = \"{name}\"\npath = \"{name}.wasm\"\n{extra}\n")
    }

    const MODEL_AND_TOOLS: [HookKind; 2] = [HookKind::Model, HookKind::Tools];

    #[test]
    fn a_hook_below_others_is_misplaced_once_in_each_stack() {
        let entries = [entry("a", ""), entry("b", "kind = \"model\""), entry("watch", "")].concat();
        assert_eq!(
            misplaced(&entries, &MODEL_AND_TOOLS, &MODEL_AND_TOOLS),
            ["watch model/main: a, b", "watch tools/main: a"]
        );
        assert_eq!(
            misplaced(&entries, &MODEL_AND_TOOLS, &[HookKind::Tools]),
            ["watch tools/main: a"],
            "only the kinds it declares"
        );
        assert!(misplaced(&entries, &MODEL_AND_TOOLS, &[]).is_empty());
    }

    #[test]
    fn a_hook_on_top_of_its_stacks_is_in_place() {
        let on_top = [entry("watch", ""), entry("a", "")].concat();
        assert!(misplaced(&on_top, &MODEL_AND_TOOLS, &MODEL_AND_TOOLS).is_empty());
        let other_kind = [entry("a", "kind = \"gate\""), entry("watch", "")].concat();
        assert!(misplaced(&other_kind, &MODEL_AND_TOOLS, &MODEL_AND_TOOLS).is_empty());
    }

    #[test]
    fn only_the_kinds_and_the_stack_the_hook_joins_count() {
        let narrowed = [entry("a", "kind = \"tools\""), entry("watch", "kind = \"model\"")].concat();
        assert!(misplaced(&narrowed, &MODEL_AND_TOOLS, &MODEL_AND_TOOLS).is_empty());
        let other_stack = [entry("a", ""), entry("watch", "stack = \"cheap\"")].concat();
        assert!(misplaced(&other_stack, &MODEL_AND_TOOLS, &MODEL_AND_TOOLS).is_empty());
        let same_stack = [entry("a", "stack = \"cheap\""), entry("watch", "stack = \"cheap\"")].concat();
        assert_eq!(
            misplaced(&same_stack, &[HookKind::Model], &MODEL_AND_TOOLS),
            ["watch model/cheap: a"]
        );
    }

    #[test]
    fn of_two_hooks_that_ask_the_lower_is_misplaced() {
        let entries = [entry("watch-a", ""), entry("watch-b", "")].concat();
        assert_eq!(
            misplaced(&entries, &[HookKind::Model], &MODEL_AND_TOOLS),
            ["watch-b model/main: watch-a"]
        );
    }

    #[test]
    fn a_hook_of_a_layer_below_is_not_movable() {
        let context = [HookKind::Context];
        assert_eq!(
            misplaced(&entry("a", ""), &context, &context),
            ["watch-default context/main: a (fixed)"]
        );
        let replacing = [entry("watch-default", "replace = true"), entry("a", "")].concat();
        assert_eq!(
            misplaced(&replacing, &context, &context),
            ["watch-default context/main: a (fixed)"],
            "a replacement keeps the replaced hook's place, wherever its entry is"
        );
    }
}
