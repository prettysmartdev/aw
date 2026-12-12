//! The layer stack: how the hooks of a run come together from defaults,
//! bases, plugins, the manifest, agent overrides and run-time settings.
//!
//! Layers apply in [`LayerKind`] order, lowest first, and every layer uses
//! the same two rules to change the layers below it:
//!
//! - **Add or replace.** A hook whose name no layer below uses is added,
//!   above (outside) every hook of the layers below, in the layer's order. A
//!   hook named like a hook below replaces it in its place, but only when it
//!   says so with `replace = true`; without it the name is an error
//!   ([`ManifestError::NameTaken`]), so no hook is ever replaced by
//!   accident. `replace = true` on a name no layer below has is an error too.
//! - **Remove.** `remove = ["name", …]` drops hooks of the layers below by
//!   name, before the layer adds its own. A name no layer below has is an
//!   error.
//!
//! Hooks from plugins are named `<plugin>:<hook>`, and `:` is reserved for
//! them, so a plugin's hook never shares a name with another layer's hook.
//! Plugins only add: replacing or removing a hook is for the user's own
//! layers, which name a plugin's hook in full to replace or remove it.
//! A hook's name scopes its state and, later, its commands
//! (`/<plugin>:<hook>:<command>`), so the prefix keeps those apart too.

use crate::manifest::{ManifestError, NAMESPACE_SEPARATOR, Removal};
use crate::source::Location;

/// Where a layer sits in the stack. Variants are in stack order, lowest
/// first; a higher layer changes the layers below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LayerKind {
    /// The release's default hooks (`[aw] defaults`).
    Defaults,
    /// A base the manifest `extends` (#10).
    Base,
    /// The hooks a plugin brings (#19), named `<plugin>:<hook>`.
    Plugin,
    /// The manifest's own `[[hook]]` entries and `remove`.
    Manifest,
    /// The overrides of an `[[agent]]` a thread runs (#20).
    Agent,
    /// Changes made while the session runs: settings (#17) and edits (#28).
    Runtime,
}

impl LayerKind {
    /// What a hook of this layer is, for messages: `a default hook`.
    pub fn describe(self) -> &'static str {
        match self {
            LayerKind::Defaults => "a default hook",
            LayerKind::Base => "a hook of the base manifest",
            LayerKind::Plugin => "a plugin's hook",
            LayerKind::Manifest => "a hook of the manifest",
            LayerKind::Agent => "a hook of the agent's overrides",
            LayerKind::Runtime => "a hook changed during the session",
        }
    }
}

/// The layers that are the user's own, and so may replace and remove hooks
/// below them: every [`LayerKind`] but the defaults and plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserLayer {
    /// A base the manifest `extends`.
    Base,
    /// The manifest's own entries.
    Manifest,
    /// An `[[agent]]`'s overrides.
    Agent,
    /// Changes made while the session runs.
    Runtime,
}

impl From<UserLayer> for LayerKind {
    fn from(layer: UserLayer) -> Self {
        match layer {
            UserLayer::Base => LayerKind::Base,
            UserLayer::Manifest => LayerKind::Manifest,
            UserLayer::Agent => LayerKind::Agent,
            UserLayer::Runtime => LayerKind::Runtime,
        }
    }
}

/// One hook a layer adds or replaces.
#[derive(Debug, Clone)]
pub struct LayerHook<T> {
    /// Its name.
    pub name: String,
    /// Whether it replaces the hook of the same name below
    /// (`replace = true`).
    pub replace: bool,
    /// Where it is written, when it is in a file.
    pub location: Option<Location>,
    /// The hook itself.
    pub value: T,
}

/// One layer of the stack.
#[derive(Debug, Clone)]
pub struct Layer<T> {
    kind: LayerKind,
    hooks: Vec<LayerHook<T>>,
    remove: Vec<Removal>,
}

impl<T> Layer<T> {
    /// The release's defaults: hooks by name, in stack order.
    pub fn defaults(hooks: impl IntoIterator<Item = (String, T)>) -> Self {
        Self {
            kind: LayerKind::Defaults,
            hooks: hooks
                .into_iter()
                .map(|(name, value)| LayerHook {
                    name,
                    replace: false,
                    location: None,
                    value,
                })
                .collect(),
            remove: Vec::new(),
        }
    }

    /// The hooks of plugin `plugin`, named `<plugin>:<hook>`. They only add.
    pub fn plugin(plugin: &str, hooks: impl IntoIterator<Item = (String, Option<Location>, T)>) -> Self {
        Self {
            kind: LayerKind::Plugin,
            hooks: hooks
                .into_iter()
                .map(|(name, location, value)| LayerHook {
                    name: format!("{plugin}{NAMESPACE_SEPARATOR}{name}"),
                    replace: false,
                    location,
                    value,
                })
                .collect(),
            remove: Vec::new(),
        }
    }

    /// One of the user's own layers, which may also replace and remove.
    /// Plugins and defaults have constructors of their own, so `kind` names
    /// none of them.
    pub fn user(kind: UserLayer, hooks: Vec<LayerHook<T>>, remove: Vec<Removal>) -> Self {
        Self {
            kind: kind.into(),
            hooks,
            remove,
        }
    }

    /// Where the layer sits.
    pub fn kind(&self) -> LayerKind {
        self.kind
    }
}

/// A hook of the merged stack, and the layer it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged<T> {
    /// Its name.
    pub name: String,
    /// The layer it comes from.
    pub layer: LayerKind,
    /// The hook itself.
    pub value: T,
}

/// Applies `layers` in [`LayerKind`] order and returns the hooks of the
/// run, outermost first.
pub fn merge<T>(mut layers: Vec<Layer<T>>) -> Result<Vec<Merged<T>>, ManifestError> {
    layers.sort_by_key(Layer::kind);
    let mut stack: Vec<Merged<T>> = Vec::new();
    for layer in layers {
        for removal in &layer.remove {
            let Some(index) = stack.iter().position(|hook| hook.name == removal.name) else {
                return Err(not_below(
                    &stack,
                    &removal.name,
                    "remove",
                    Some(removal.location.clone()),
                ));
            };
            stack.remove(index);
        }
        let mut added = Vec::new();
        for hook in layer.hooks {
            let below = stack.iter().position(|merged| merged.name == hook.name);
            match (below, hook.replace) {
                (Some(index), true) => {
                    stack[index] = Merged {
                        name: hook.name,
                        layer: layer.kind,
                        value: hook.value,
                    };
                }
                (Some(index), false) => {
                    return Err(ManifestError::NameTaken {
                        below: stack[index].layer.describe().to_string(),
                        name: hook.name,
                        location: hook.location,
                    });
                }
                (None, true) => return Err(not_below(&stack, &hook.name, "replace", hook.location)),
                (None, false) => added.push(Merged {
                    name: hook.name,
                    layer: layer.kind,
                    value: hook.value,
                }),
            }
        }
        added.append(&mut stack);
        stack = added;
    }
    Ok(stack)
}

fn not_below<T>(stack: &[Merged<T>], name: &str, field: &'static str, location: Option<Location>) -> ManifestError {
    ManifestError::NotBelow {
        name: name.to_string(),
        field,
        known: stack.iter().map(|hook| hook.name.clone()).collect(),
        location: location.map(Box::new),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(names: &[(&str, bool)], remove: &[&str]) -> Layer<&'static str> {
        Layer::user(
            UserLayer::Manifest,
            names
                .iter()
                .map(|(name, replace)| LayerHook {
                    name: (*name).to_string(),
                    replace: *replace,
                    location: None,
                    value: "manifest",
                })
                .collect(),
            remove
                .iter()
                .map(|name| Removal {
                    name: (*name).to_string(),
                    location: crate::SourceFile::new("aw.toml", "").location(0..0),
                })
                .collect(),
        )
    }

    fn defaults() -> Layer<&'static str> {
        Layer::defaults(["driver", "context", "gate"].map(|name| (name.to_string(), "default")))
    }

    fn names<T>(merged: &[Merged<T>]) -> Vec<&str> {
        merged.iter().map(|hook| hook.name.as_str()).collect()
    }

    #[test]
    fn new_hooks_stack_above_the_layers_below() {
        let merged = merge(vec![user(&[("outer", false), ("model", false)], &[]), defaults()]).unwrap();
        assert_eq!(names(&merged), ["outer", "model", "driver", "context", "gate"]);
        assert_eq!(merged[0].layer, LayerKind::Manifest);
        assert_eq!(merged[2].layer, LayerKind::Defaults);
    }

    #[test]
    fn replacing_keeps_the_place_and_must_be_asked_for() {
        let merged = merge(vec![defaults(), user(&[("context", true), ("outer", false)], &[])]).unwrap();
        assert_eq!(names(&merged), ["outer", "driver", "context", "gate"]);
        assert_eq!(merged[2].value, "manifest");

        match merge(vec![defaults(), user(&[("gate", false)], &[])]) {
            Err(ManifestError::NameTaken { name, below, .. }) => {
                assert_eq!((name.as_str(), below.as_str()), ("gate", "a default hook"));
            }
            other => panic!("unexpected {other:?}"),
        }
        match merge(vec![defaults(), user(&[("gaet", true)], &[])]) {
            Err(ManifestError::NotBelow { name, field, known, .. }) => {
                assert_eq!((name.as_str(), field), ("gaet", "replace"));
                assert_eq!(known, ["driver", "context", "gate"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn remove_drops_hooks_below_before_the_layer_adds() {
        let merged = merge(vec![defaults(), user(&[("gate", false)], &["gate", "context"])]).unwrap();
        assert_eq!(names(&merged), ["gate", "driver"]);
        assert!(matches!(
            merge(vec![defaults(), user(&[], &["shell"])]),
            Err(ManifestError::NotBelow { field: "remove", .. })
        ));
    }

    #[test]
    fn plugin_hooks_are_namespaced_and_never_replace() {
        let plugin = Layer::plugin("devtools", [("gate".to_string(), None, "plugin")]);
        let merged = merge(vec![defaults(), plugin.clone()]).unwrap();
        assert_eq!(names(&merged), ["devtools:gate", "driver", "context", "gate"]);
        assert_eq!(merged[0].layer, LayerKind::Plugin);

        let replaced = merge(vec![
            defaults(),
            plugin.clone(),
            user(&[("devtools:gate", true), ("mine", false)], &[]),
        ])
        .unwrap();
        assert_eq!(names(&replaced), ["mine", "devtools:gate", "driver", "context", "gate"]);
        assert_eq!(replaced[1].value, "manifest");

        let removed = merge(vec![defaults(), plugin.clone(), user(&[], &["devtools:gate"])]).unwrap();
        assert_eq!(names(&removed), ["driver", "context", "gate"]);

        match merge(vec![defaults(), plugin.clone(), plugin]) {
            Err(ManifestError::NameTaken { below, .. }) => assert_eq!(below, "a plugin's hook"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn layers_apply_in_stack_order_whatever_order_they_are_given() {
        let base = Layer::user(
            UserLayer::Base,
            vec![LayerHook {
                name: "shell".into(),
                replace: false,
                location: None,
                value: "base",
            }],
            Vec::new(),
        );
        let merged = merge(vec![user(&[("shell", true)], &[]), base, defaults()]).unwrap();
        assert_eq!(names(&merged), ["shell", "driver", "context", "gate"]);
        assert_eq!(merged[0].value, "manifest");
    }
}
