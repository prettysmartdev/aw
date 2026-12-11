//! The default hooks a release ships, merged under every manifest that keeps
//! `[aw] defaults = true`.

use std::path::{Path, PathBuf};

use crate::digest::Digest;
use crate::manifest::HookKind;

/// The default hooks, each at the bottom of its kind's main stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Defaults {
    hooks: Vec<DefaultHook>,
}

/// One default hook. A manifest entry with the same name replaces it in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultHook {
    /// The hook's name, conventionally its kind.
    pub name: String,
    /// The hook's kind.
    pub kind: HookKind,
    /// The component file.
    pub path: PathBuf,
    /// The digest the release pins it to.
    pub sha256: Option<Digest>,
}

/// The default hooks, in stack order: name, kind and component file.
const BUILTIN: [(&str, HookKind, &str); 6] = [
    ("driver", HookKind::Driver, "aw_driver_default.wasm"),
    ("input", HookKind::Input, "aw_input_stdin.wasm"),
    ("context", HookKind::Context, "aw_context_basic.wasm"),
    ("gate", HookKind::Gate, "aw_gate_ask.wasm"),
    ("output", HookKind::Output, "aw_output_cli.wasm"),
    ("prompt", HookKind::Prompt, "aw_output_cli.wasm"),
];

impl Defaults {
    /// The defaults built into this build of aw: the components in
    /// `guest/components/`, as `make guest` builds them into the workspace's
    /// `target/wasm32-wasip3/release/`. Released binaries will pin them by
    /// digest instead (#6).
    pub fn builtin() -> Self {
        Self::from_dir(&Self::builtin_dir())
    }

    /// Where the components built into this build of aw are: the default
    /// hooks and the other components in `guest/components/`.
    pub fn builtin_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip3/release")
    }

    /// The built-in default hooks, with their components in `dir`.
    pub fn from_dir(dir: &Path) -> Self {
        Self::new(
            BUILTIN
                .iter()
                .map(|(name, kind, file)| DefaultHook {
                    name: (*name).to_string(),
                    kind: *kind,
                    path: dir.join(file),
                    sha256: None,
                })
                .collect(),
        )
    }

    /// A custom set of defaults, in stack order.
    pub fn new(hooks: Vec<DefaultHook>) -> Self {
        Self { hooks }
    }

    /// The default hooks.
    pub fn hooks(&self) -> &[DefaultHook] {
        &self.hooks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_kind_has_one_hook() {
        let defaults = Defaults::from_dir(Path::new("/components"));
        let kinds: Vec<_> = defaults.hooks().iter().map(|hook| hook.kind).collect();
        assert_eq!(
            kinds,
            [
                HookKind::Driver,
                HookKind::Input,
                HookKind::Context,
                HookKind::Gate,
                HookKind::Output,
                HookKind::Prompt
            ]
        );
        assert_eq!(
            defaults.hooks()[0].path,
            Path::new("/components/aw_driver_default.wasm")
        );
    }
}
