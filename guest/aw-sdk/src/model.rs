//! Model hooks: LLM backends and the middleware that wraps them.

use crate::bindings::aw::hooks::model as host;
use crate::{Events, Next, Request, Result};

/// A model backend, or middleware around one (retry, cache, routing).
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

/// Starts a completion on the model stack.
pub async fn complete(req: Request) -> Result<Events> {
    host::complete(req).await.map(Events::from_reader)
}

impl<H: Model + ?Sized> Next<H> {
    /// Passes the completion to the next model hook.
    pub async fn complete(&self, req: Request) -> Result<Events> {
        complete(req).await
    }
}

#[doc(hidden)]
pub mod export {
    use wit_bindgen::StreamReader;

    use super::Model;
    use crate::bindings::exports::model::wit_stream;
    use crate::{Init, ModelEvent, Next, Request, Result};

    pub async fn complete<H: Model + Init + 'static>(req: Request) -> Result<StreamReader<ModelEvent>> {
        let events = crate::init::instance::<H>()?.complete(req, &Next::new()).await?;
        Ok(events.into_reader(wit_stream::new::<ModelEvent>))
    }
}
