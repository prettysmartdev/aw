//! Context hooks: what the model sees.

use crate::bindings::aw::hooks::context as host;
use crate::{Next, Request, Result};

/// Builds the model request: system prompt, memory, skills, tools.
///
/// ```
/// use aw::prelude::*;
///
/// /// Tells the model which project it works on.
/// #[derive(serde::Deserialize)]
/// struct Project {
///     name: String,
/// }
///
/// #[aw::hook]
/// impl Context for Project {
///     async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
///         let mut req = next.prepare(req).await?;
///         req.system.push(format!("You are working on {}.", self.name));
///         Ok(req)
///     }
/// }
/// ```
pub trait Context {
    /// Returns `req` with this hook's context added.
    async fn prepare(&self, req: Request, next: &Next<Self>) -> Result<Request>;
}

/// Prepares `req` with the context stack.
pub async fn prepare(req: Request) -> Result<Request> {
    Ok(host::prepare(req.into()).await?.into())
}

impl<H: Context + ?Sized> Next<H> {
    /// Lets the next context hook prepare `req`.
    pub async fn prepare(&self, req: Request) -> Result<Request> {
        prepare(req).await
    }
}

#[doc(hidden)]
pub mod export {
    use super::Context;
    use crate::bindings::types as wit;
    use crate::{Init, Next, Result};

    pub async fn prepare<H: Context + Init + 'static>(req: wit::Request) -> Result<wit::Request> {
        Ok(crate::init::instance::<H>()?
            .prepare(req.into(), &Next::new())
            .await?
            .into())
    }
}
