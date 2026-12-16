//! What hooks ask of the running agent's manifest through
//! `aw:host/manifest`, and how the session answers.
//!
//! The engine checks the `manifest` grant and passes each call to the
//! session's frontend through [`crate::SessionFrontend::manifest`], which
//! resolves, classifies, asks the user and writes: the same steps as any
//! reload, in the layer that knows how.

use aw_data::manifest::{Class, Edit};
use tokio::sync::oneshot;

/// One call a hook made through `aw:host/manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestCall {
    /// The manifest file as written, and the hooks the layers below add.
    Current,
    /// What a batch of edits would change, changing nothing.
    Preview(Vec<Edit>),
    /// A batch to apply, all or nothing.
    Apply(Vec<Edit>),
    /// Restore the file as it was before the last batch applied.
    Undo,
    /// aw's published components, which an edit may add.
    Available,
}

impl ManifestCall {
    /// The call's name in `aw:host/manifest`.
    pub fn name(&self) -> &'static str {
        match self {
            ManifestCall::Current => "current",
            ManifestCall::Preview(_) => "preview",
            ManifestCall::Apply(_) => "apply",
            ManifestCall::Undo => "undo",
            ManifestCall::Available => "available",
        }
    }
}

/// A call and the hook that made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestRequest {
    /// The calling hook's name.
    pub hook: String,
    /// What it asks.
    pub call: ManifestCall,
}

/// When a batch of edits takes effect in the running session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppliesAt {
    /// It may apply mid-turn: at the driver's next step boundary if the
    /// driver offers one, otherwise at the next turn.
    NextStep,
    /// At the next turn boundary.
    NextTurn,
    /// Only when aw restarts.
    Restart,
}

/// What a batch of edits changes, as the hook is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditSummary {
    /// How it changes what the agent can do.
    pub class: Class,
    /// When it takes effect, with every edit still waiting to apply.
    pub applies: AppliesAt,
    /// The manifest file's unified diff.
    pub diff: String,
    /// One line per capability gained or lost, and per other change.
    pub changes: Vec<String>,
}

/// The answer to a [`ManifestCall`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestAnswer {
    /// For [`ManifestCall::Current`].
    Current(String),
    /// For [`ManifestCall::Available`].
    Available(Vec<aw_data::AvailableComponent>),
    /// For the other calls.
    Summary(EditSummary),
}

/// Why a [`ManifestCall`] changed nothing. Each message is worded for the
/// hook, which may show it to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestRefusal {
    /// The hook may not make this edit.
    Denied(String),
    /// An edit does not apply, or the result does not load.
    Invalid(String),
    /// The file changed on disk since the session loaded it.
    Conflict(String),
    /// The batch widens and nobody is at the terminal to approve it.
    NeedsApproval(String),
    /// The user declined.
    Declined,
    /// Writing failed, or the new hooks could not be fetched or started.
    Failed(String),
}

/// A call on its way to the session's run loop.
pub(crate) struct ManifestMessage {
    pub(crate) request: ManifestRequest,
    pub(crate) reply: oneshot::Sender<Result<ManifestAnswer, ManifestRefusal>>,
}
