//! Model hooks: LLM backends and the middleware that wraps them.

use crate::bindings::aw::hooks::model as host;
use crate::{Events, Next, Request, Result};

/// A model backend, or middleware around one (retry, cache, routing).
///
/// An error returned from [`Model::complete`] reaches the caller as the
/// stream's [`ModelEvent::Error`](crate::ModelEvent::Error), the one way a
/// completion fails.
///
/// ```
/// use aw::prelude::*;
///
/// /// Replies with the last user message.
/// #[derive(serde::Deserialize)]
/// struct Echo;
///
/// #[aw::hook]
/// impl Model for Echo {
///     async fn complete(&self, req: Request) -> aw::Result<Events> {
///         let text = req.messages.last().map(Message::text).unwrap_or_default();
///         Ok(Events::new([ModelEvent::TextDelta(text), ModelEvent::Stop(StopReason::EndTurn)]))
///     }
/// }
/// ```
pub trait Model {
    /// Starts a completion of `req` and returns its events.
    async fn complete(&self, req: Request, next: &Next<Self>) -> Result<Events>;
}

/// Starts a completion on the model stack. A failure, also one before the
/// completion starts, is its error event; [`Events::text`] returns it.
pub async fn complete(req: Request) -> Events {
    Events::from_reader(host::complete(req.into()).await)
}

impl<H: Model + ?Sized> Next<H> {
    /// Passes the completion to the next model hook.
    pub async fn complete(&self, req: Request) -> Events {
        complete(req).await
    }
}

#[doc(hidden)]
pub mod export {
    use wit_bindgen::StreamReader;

    use super::Model;
    use crate::bindings::exports::model::wit_stream;
    use crate::bindings::types as wit;
    use crate::{Events, Init, Next};

    pub async fn complete<H: Model + Init + 'static>(req: wit::Request) -> StreamReader<wit::ModelEvent> {
        let events = match crate::init::instance::<H>() {
            Ok(hook) => hook.complete(req.into(), &Next::new()).await,
            Err(error) => Err(error),
        };
        events
            .unwrap_or_else(Events::failed)
            .into_reader(wit_stream::new::<wit::ModelEvent>)
    }
}
