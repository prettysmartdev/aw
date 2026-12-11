//! [`Next`]: the rest of a hook's stack.

use std::marker::PhantomData;

/// The hooks below this one in its stack, for middleware to pass calls to.
///
/// Every hook trait method takes `next: &Next<Self>`; a hook that never calls
/// it may leave the parameter out, and `#[aw::hook]` adds it. Calling `next`
/// makes the hook middleware: the host links it to the next hook of its
/// stack, or to the kind's built-in terminal answer when there is none (see
/// the manifest documentation).
///
/// ```
/// use aw::prelude::*;
///
/// /// Adds a line to every system prompt.
/// #[derive(serde::Deserialize)]
/// struct Signature;
///
/// #[aw::hook]
/// impl Context for Signature {
///     async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
///         let mut req = next.prepare(req).await?;
///         req.system.push("Sign every answer with a haiku.".to_string());
///         Ok(req)
///     }
/// }
/// ```
pub struct Next<H: ?Sized> {
    kind: PhantomData<fn(&H)>,
}

impl<H: ?Sized> Next<H> {
    pub(crate) fn new() -> Self {
        Self { kind: PhantomData }
    }
}
