//! Gate hooks: whether a tool call may run.

use crate::bindings::aw::hooks::gate as host;
use crate::{Decision, Next, Result, ToolCall};

/// Decides whether a tool call may run.
///
/// Gates stack: the first decision other than [`Decision::Pass`] wins, and
/// when every gate passes the call is denied.
///
/// ```
/// use aw::prelude::*;
///
/// /// Refuses tools whose name starts with `delete`.
/// #[derive(serde::Deserialize)]
/// struct NoDelete;
///
/// #[aw::hook]
/// impl Gate for NoDelete {
///     async fn check(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<Decision> {
///         if call.name.starts_with("delete") {
///             return Ok(Decision::Deny("deleting is not allowed".into()));
///         }
///         next.check(call).await
///     }
/// }
/// ```
pub trait Gate {
    /// Allows (possibly rewriting), denies or passes on `call`.
    async fn check(&self, call: ToolCall, next: &Next<Self>) -> Result<Decision>;
}

/// Asks the gate stack about `call`.
pub async fn check(call: ToolCall) -> Result<Decision> {
    host::check(call).await
}

impl<H: Gate + ?Sized> Next<H> {
    /// Asks the gates below this one.
    pub async fn check(&self, call: ToolCall) -> Result<Decision> {
        check(call).await
    }
}

#[doc(hidden)]
pub mod export {
    use super::Gate;
    use crate::{Decision, Init, Next, Result, ToolCall};

    pub async fn check<H: Gate + Init + 'static>(call: ToolCall) -> Result<Decision> {
        crate::init::instance::<H>()?.check(call, &Next::new()).await
    }
}
