//! Step boundaries within a driver's turn.

use crate::Result;
use crate::bindings::aw::host::turn as host;

/// What the host did at a call to [`step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StepOutcome {
    /// No reload applied.
    Unchanged,
    /// A reload applied. List [the tools](crate::tools::list) again before
    /// the next completion.
    Reloaded,
    /// A queued reload must wait for the turn boundary.
    Deferred,
}

/// Lets the host apply a queued manifest reload between tool steps.
///
/// Call this after all calls have returned and every tool result has been
/// appended to the conversation, before requesting the next completion.
/// Only changes confined to model, context, tools and gate hooks can apply
/// here. A driver that skips this call leaves reloads for the turn boundary.
///
/// If the caller is not the session's driver or another hook still has a
/// call in flight, the host returns [`StepOutcome::Unchanged`].
pub async fn step() -> Result<StepOutcome> {
    Ok(match host::step().await {
        host::StepOutcome::Unchanged => StepOutcome::Unchanged,
        host::StepOutcome::Reloaded => StepOutcome::Reloaded,
        host::StepOutcome::Deferred => StepOutcome::Deferred,
    })
}
