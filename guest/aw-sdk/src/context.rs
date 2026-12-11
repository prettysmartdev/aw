//! Context hooks: what the model sees.

use crate::bindings::aw::hooks::context as host;
use crate::{Next, Request, Result};

/// Builds the model request: system prompt, memory, skills, tools.
///
/// See [`Next`] for an example.
pub trait Context {
    /// Returns `req` with this hook's context added.
    async fn prepare(&self, req: Request, next: &Next<Self>) -> Result<Request>;
}

/// Prepares `req` with the context stack.
pub async fn prepare(req: Request) -> Result<Request> {
    host::prepare(req).await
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
    use crate::{Init, Next, Request, Result};

    pub async fn prepare<H: Context + Init + 'static>(req: Request) -> Result<Request> {
        crate::init::instance::<H>()?.prepare(req, &Next::new()).await
    }
}
