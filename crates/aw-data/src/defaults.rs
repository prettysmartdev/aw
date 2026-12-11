//! The default hooks a release ships, merged under every manifest that keeps
//! `[aw] defaults = true`.

use std::path::PathBuf;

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

impl Defaults {
    /// The defaults built into this release.
    ///
    /// Phase 2 (#3) registers the default driver, input, context, gate and
    /// output components here; until then a manifest lists every hook.
    pub fn builtin() -> Self {
        Self::default()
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
