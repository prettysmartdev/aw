//! The running agent's manifest through `aw:host/manifest`: read it, and
//! change it one structured edit at a time.
//!
//! A hook uses this only with the grant `permissions = { manifest = true }`
//! in its manifest entry; ask for it with
//! `#[aw::tools(permissions(manifest))]`. The host makes each edit with the
//! file's comments and order kept and hands the result to the same reload
//! as any other change: it is classified, the user approves it at the
//! terminal when it widens what the agent can do, and [`Summary::applies`]
//! says when it can take effect. No hook can edit its own entry, or any
//! entry that holds `manifest`.
//!
//! ```no_run
//! use aw::manifest::{self, Edit, Position};
//!
//! # async fn demo() -> Result<(), manifest::ManifestError> {
//! let retry = Edit::add_hook("name = \"retry\"\nkind = \"model\"\nsource = \"aw:model-retry@0.1\"")
//!     .at(Position::First);
//! let summary = manifest::apply(&[retry, Edit::set_config("llm", "model", "claude-sonnet-5-5")]).await?;
//! println!("{} change:\n{}", summary.class, summary.diff);
//! # Ok(())
//! # }
//! ```

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bindings::aw::host::manifest as host;

/// Where a hook goes among the manifest file's hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Position {
    /// Before every other hook.
    First,
    /// After every other hook.
    Last,
    /// Just before the named hook.
    Before(String),
    /// Just after the named hook.
    After(String),
}

/// One change to the manifest file. Build one with its constructors.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Edit {
    /// Adds a whole `[[hook]]` table, with or without its header.
    AddHook {
        /// The table, as TOML.
        toml: String,
        /// Where it goes; last when none.
        position: Option<Position>,
    },
    /// Removes a hook: the file's entry, or a default's through
    /// `[aw] remove`.
    RemoveHook(String),
    /// Sets one key of a hook's `config` to a TOML value; text that is not
    /// one is taken as a string.
    SetConfig {
        /// The hook.
        hook: String,
        /// The key.
        key: String,
        /// The value.
        value: String,
    },
    /// Removes one key of a hook's `config`.
    UnsetConfig {
        /// The hook.
        hook: String,
        /// The key.
        key: String,
    },
    /// Replaces a hook's `permissions` table.
    SetPermissions {
        /// The hook.
        hook: String,
        /// The table, inline or as its keys.
        toml: String,
    },
    /// Replaces a hook's `limits` table.
    SetLimits {
        /// The hook.
        hook: String,
        /// The table, inline or as its keys.
        toml: String,
    },
    /// Moves a hook among the file's hooks.
    MoveHook {
        /// The hook.
        hook: String,
        /// Where it goes.
        position: Position,
    },
    /// Sets `stack` or `uses` on a hook.
    SetBinding {
        /// The hook.
        hook: String,
        /// `stack = "…"`, `uses = { … }` or both.
        toml: String,
    },
}

impl Edit {
    /// Adds the `[[hook]]` table `toml`, last.
    pub fn add_hook(toml: impl Into<String>) -> Self {
        Edit::AddHook {
            toml: toml.into(),
            position: None,
        }
    }

    /// An [`Edit::AddHook`] at `position`; other edits are unchanged.
    pub fn at(self, position: Position) -> Self {
        match self {
            Edit::AddHook { toml, .. } => Edit::AddHook {
                toml,
                position: Some(position),
            },
            other => other,
        }
    }

    /// Removes hook `name`.
    pub fn remove_hook(name: impl Into<String>) -> Self {
        Edit::RemoveHook(name.into())
    }

    /// Sets `hook`'s config `key` to `value`.
    pub fn set_config(hook: impl Into<String>, key: impl Into<String>, value: impl Into<String>) -> Self {
        Edit::SetConfig {
            hook: hook.into(),
            key: key.into(),
            value: value.into(),
        }
    }

    /// Removes `hook`'s config `key`.
    pub fn unset_config(hook: impl Into<String>, key: impl Into<String>) -> Self {
        Edit::UnsetConfig {
            hook: hook.into(),
            key: key.into(),
        }
    }

    /// Replaces `hook`'s permissions with `toml`.
    pub fn set_permissions(hook: impl Into<String>, toml: impl Into<String>) -> Self {
        Edit::SetPermissions {
            hook: hook.into(),
            toml: toml.into(),
        }
    }

    /// Replaces `hook`'s limits with `toml`.
    pub fn set_limits(hook: impl Into<String>, toml: impl Into<String>) -> Self {
        Edit::SetLimits {
            hook: hook.into(),
            toml: toml.into(),
        }
    }

    /// Moves `hook` to `position`.
    pub fn move_hook(hook: impl Into<String>, position: Position) -> Self {
        Edit::MoveHook {
            hook: hook.into(),
            position,
        }
    }

    /// Sets `hook`'s `stack` or `uses` from `toml`.
    pub fn bind(hook: impl Into<String>, toml: impl Into<String>) -> Self {
        Edit::SetBinding {
            hook: hook.into(),
            toml: toml.into(),
        }
    }
}

/// How a change affects what the agent can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Class {
    /// It can do less.
    Narrowing,
    /// It can do the same.
    Neutral,
    /// It can do more: the user approved it.
    Widening,
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Class::Narrowing => "narrowing",
            Class::Neutral => "neutral",
            Class::Widening => "widening",
        })
    }
}

/// When a batch of manifest edits can take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum AppliesAt {
    /// At the next step boundary if the driver calls [`crate::turn::step`],
    /// otherwise at the next turn.
    NextStep,
    /// At the next turn boundary.
    NextTurn,
    /// Only when aw restarts.
    Restart,
}

/// What a batch of edits changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Summary {
    /// How it changes what the agent can do.
    pub class: Class,
    /// When the change can take effect.
    pub applies: AppliesAt,
    /// The manifest file's unified diff, without colour.
    pub diff: String,
    /// One line per capability gained or lost, and per other change.
    pub changes: Vec<String>,
}

/// The summary returned by [`preview`].
pub type Preview = Summary;

/// One of aw's published components, as [`available`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Component {
    /// How a `[[hook]]` names it: `aw:<name>@<version>`, or a file in a
    /// development build.
    pub source: String,
    /// The `[[hook]]` line that names it, `source = "…"` or `path = "…"`.
    pub entry: String,
    /// The hook kinds it exports, and `commands` when it offers slash
    /// commands.
    pub kinds: Vec<String>,
    /// What it does, in one line.
    pub description: String,
    /// The grants it asks for, as `aw check` lists them.
    pub grants: Vec<String>,
    /// Every key its `config` may set.
    pub config: Vec<ConfigKey>,
}

/// One key of a component's `config`, as [`available`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ConfigKey {
    /// The key, as `config = { … }` names it.
    pub key: String,
    /// What it does.
    pub doc: String,
    /// What it takes, in words, such as `a list of strings`.
    pub takes: String,
    /// Its value when left out, as TOML writes it, or in words when it is
    /// worked out at run time.
    pub default: Option<String>,
    /// Whether the hook cannot start without it.
    pub required: bool,
    /// Whether it holds a secret, written as `{ env = "NAME" }`.
    pub secret: bool,
}

/// One key of a `[[hook]]` table, of its `permissions` or of its `limits`,
/// as [`reference()`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ManifestKey {
    /// The key, as its table names it.
    pub key: String,
    /// What it takes, in words, such as `a whole number from 1 to 3600000`.
    pub takes: String,
    /// What it is when left out, as TOML writes it or in words; `None`
    /// when leaving it out means nothing.
    pub default: Option<String>,
    /// The key with an example value, as a line of its table, such as
    /// `call_timeout_ms = 300000`.
    pub example: String,
    /// What it does.
    pub doc: String,
}

/// Every key the running aw reads in a `[[hook]]` table, its
/// `permissions` and its `limits`, as [`reference()`] lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HookReference {
    /// The keys of a `[[hook]]` table.
    pub hook: Vec<ManifestKey>,
    /// The grants a `permissions` table may hold.
    pub permissions: Vec<ManifestKey>,
    /// The keys of a `limits` table.
    pub limits: Vec<ManifestKey>,
}

/// Why a manifest call changed nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ManifestError {
    /// The hook lacks the `manifest` grant, or an edit targets its own
    /// entry or an entry that holds `manifest`.
    Denied(String),
    /// An edit does not apply, or the result does not load.
    Invalid(String),
    /// The manifest file changed on disk since the session loaded it.
    Conflict(String),
    /// The batch widens and nobody is at the terminal to approve it.
    NeedsApproval(String),
    /// The user declined the batch.
    Declined,
    /// Writing failed, or the new hooks could not be fetched or start.
    Failed(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::Denied(message)
            | ManifestError::Invalid(message)
            | ManifestError::Conflict(message)
            | ManifestError::NeedsApproval(message)
            | ManifestError::Failed(message) => f.write_str(message),
            ManifestError::Declined => f.write_str("the user declined the change; nothing changed"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl From<ManifestError> for crate::Error {
    fn from(error: ManifestError) -> Self {
        match error {
            ManifestError::Denied(message) => crate::Error::Denied(message),
            ManifestError::Invalid(message) => crate::Error::InvalidInput(message),
            other => crate::Error::Failed(other.to_string()),
        }
    }
}

fn error(error: host::Error) -> ManifestError {
    match error {
        host::Error::Denied(message) => ManifestError::Denied(message),
        host::Error::Invalid(message) => ManifestError::Invalid(message),
        host::Error::Conflict(message) => ManifestError::Conflict(message),
        host::Error::NeedsApproval(message) => ManifestError::NeedsApproval(message),
        host::Error::Declined => ManifestError::Declined,
        host::Error::Failed(message) => ManifestError::Failed(message),
    }
}

fn position(position: &Position) -> host::Position {
    match position {
        Position::First => host::Position::First,
        Position::Last => host::Position::Last,
        Position::Before(name) => host::Position::Before(name.clone()),
        Position::After(name) => host::Position::After(name.clone()),
    }
}

fn to_wit(edit: &Edit) -> host::Edit {
    let table = |hook: &String, toml: &String| host::HookToml {
        hook: hook.clone(),
        toml: toml.clone(),
    };
    match edit {
        Edit::AddHook { toml, position: at } => host::Edit::AddHook(host::Add {
            toml: toml.clone(),
            position: at.as_ref().map(position),
        }),
        Edit::RemoveHook(name) => host::Edit::RemoveHook(name.clone()),
        Edit::SetConfig { hook, key, value } => host::Edit::SetConfig(host::SetConfig {
            hook: hook.clone(),
            key: key.clone(),
            value: value.clone(),
        }),
        Edit::UnsetConfig { hook, key } => host::Edit::UnsetConfig(host::ConfigKey {
            hook: hook.clone(),
            key: key.clone(),
        }),
        Edit::SetPermissions { hook, toml } => host::Edit::SetPermissions(table(hook, toml)),
        Edit::SetLimits { hook, toml } => host::Edit::SetLimits(table(hook, toml)),
        Edit::MoveHook { hook, position: at } => host::Edit::MoveHook(host::Move {
            hook: hook.clone(),
            position: position(at),
        }),
        Edit::SetBinding { hook, toml } => host::Edit::SetBinding(table(hook, toml)),
    }
}

fn summary_of(summary: host::Summary) -> Summary {
    Summary {
        class: match summary.class {
            host::Class::Narrowing => Class::Narrowing,
            host::Class::Neutral => Class::Neutral,
            host::Class::Widening => Class::Widening,
        },
        applies: match summary.applies {
            host::AppliesAt::NextStep => AppliesAt::NextStep,
            host::AppliesAt::NextTurn => AppliesAt::NextTurn,
            host::AppliesAt::Restart => AppliesAt::Restart,
        },
        diff: summary.diff,
        changes: summary.changes,
    }
}

/// aw's published components, which [`Edit::add_hook`] can add.
pub async fn available() -> Result<Vec<Component>, ManifestError> {
    let components = host::available().await.map_err(error)?;
    Ok(components
        .into_iter()
        .map(|info| Component {
            source: info.source,
            entry: info.entry,
            kinds: info.kinds,
            description: info.description,
            grants: info.grants,
            config: info
                .config
                .into_iter()
                .map(|key| ConfigKey {
                    key: key.key,
                    doc: key.doc,
                    takes: key.takes,
                    default: key.default,
                    required: key.required,
                    secret: key.secret,
                })
                .collect(),
        })
        .collect())
}

/// Every key a `[[hook]]` table, its `permissions` and its `limits` take,
/// as the running aw reads them: what [`Edit::set_permissions`] and
/// [`Edit::set_limits`] accept. A component's own config keys are in
/// [`Component::config`].
pub async fn reference() -> Result<HookReference, ManifestError> {
    let reference = host::reference().await.map_err(error)?;
    let keys = |keys: Vec<host::ManifestKey>| {
        keys.into_iter()
            .map(|key| ManifestKey {
                key: key.key,
                takes: key.takes,
                default: key.default,
                example: key.example,
                doc: key.doc,
            })
            .collect()
    };
    Ok(HookReference {
        hook: keys(reference.hook),
        permissions: keys(reference.permissions),
        limits: keys(reference.limits),
    })
}

/// The manifest file as written, secrets as `{ env = "NAME" }`
/// references, then the hooks of aw's defaults below it, as comments.
pub async fn current() -> Result<String, ManifestError> {
    host::current().await.map_err(error)
}

/// What `edits` would change, changing nothing.
pub async fn preview(edits: &[Edit]) -> Result<Preview, ManifestError> {
    host::preview(edits.iter().map(to_wit).collect())
        .await
        .map(summary_of)
        .map_err(error)
}

/// Applies `edits`, all or nothing, asking the user first when they widen
/// what the agent can do. [`Summary::applies`] says when the reload can
/// take effect.
pub async fn apply(edits: &[Edit]) -> Result<Summary, ManifestError> {
    host::apply(edits.iter().map(to_wit).collect())
        .await
        .map(summary_of)
        .map_err(error)
}

/// Restores the manifest file as it was before the last batch applied,
/// asking the user first when that widens what the agent can do.
pub async fn undo() -> Result<Summary, ManifestError> {
    host::undo().await.map(summary_of).map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_preserve_when_the_change_can_apply() {
        for (applies, expected) in [
            (host::AppliesAt::NextStep, AppliesAt::NextStep),
            (host::AppliesAt::NextTurn, AppliesAt::NextTurn),
            (host::AppliesAt::Restart, AppliesAt::Restart),
        ] {
            let preview: Preview = summary_of(host::Summary {
                class: host::Class::Neutral,
                applies,
                diff: String::new(),
                changes: Vec::new(),
            });
            assert_eq!(preview.applies, expected);
        }
    }

    #[test]
    fn edits_convert_to_the_contract() {
        let add = Edit::add_hook("name = \"retry\"").at(Position::Before("llm".into()));
        assert!(matches!(
            to_wit(&add),
            host::Edit::AddHook(host::Add { position: Some(host::Position::Before(name)), .. }) if name == "llm"
        ));
        assert!(matches!(
            to_wit(&Edit::bind("llm", "stack = \"cheap\"")),
            host::Edit::SetBinding(host::HookToml { hook, .. }) if hook == "llm"
        ));
        assert_eq!(Edit::remove_hook("x").at(Position::First), Edit::RemoveHook("x".into()));
        assert_eq!(Class::Widening.to_string(), "widening");
        assert_eq!(
            crate::Error::from(ManifestError::Invalid("bad".into())),
            crate::Error::InvalidInput("bad".into())
        );
        assert_eq!(
            ManifestError::Declined.to_string(),
            "the user declined the change; nothing changed"
        );
    }
}
