//! Gate hooks: whether a tool call may run.
//!
//! The host asks the gate stack about every call that enters the tools
//! stack, from the driver or any other hook, and runs the call only when the
//! gates allow it. A driver therefore never calls [`check`]: it calls
//! [`crate::tools::call`], which fails with
//! [`Error::Denied`](crate::Error::Denied) when the gates deny the call.

use crate::bindings::aw::hooks::gate as host;
use crate::{CheckRequest, Decision, Next, Result};

/// Decides whether a tool call may run.
///
/// Gates stack: a gate with no opinion returns what the gates below it
/// decide, and the end of the stack denies.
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
///     async fn check(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
///         if request.call.name.starts_with("delete") {
///             return Ok(Decision::Deny("deleting is not allowed".into()));
///         }
///         next.check(request).await
///     }
/// }
/// ```
pub trait Gate {
    /// Allows the request's call (possibly with rewritten arguments),
    /// denies it, or returns what the gates below decide. The host refuses
    /// an allow that names another tool.
    async fn check(&self, request: CheckRequest, next: &Next<Self>) -> Result<Decision>;
}

/// Asks the gate stack about a call, as a gate that wraps others does. It
/// does not run the call, and the host asks the gates again when the call
/// is made: a driver or tool never needs it.
pub async fn check(request: CheckRequest) -> Result<Decision> {
    Ok(host::check(request.into()).await?.into())
}

impl<H: Gate + ?Sized> Next<H> {
    /// Asks the gates below this one.
    pub async fn check(&self, request: CheckRequest) -> Result<Decision> {
        check(request).await
    }
}

#[doc(hidden)]
pub mod export {
    use super::Gate;
    use crate::bindings::types as wit;
    use crate::{Init, Next, Result};

    pub async fn check<H: Gate + Init + 'static>(request: wit::CheckRequest) -> Result<wit::Decision> {
        Ok(crate::init::instance::<H>()?
            .check(request.into(), &Next::new())
            .await?
            .into())
    }
}
