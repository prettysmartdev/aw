//! Model hooks: LLM backends and the middleware that wraps them.

use crate::bindings::aw::hooks::model as host;
use crate::{Error, Events, ModelInfo, Next, Request, Result};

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

    /// The models the hook offers, for `aw init` and `aw add` to pick from:
    /// a backend lists its provider's; middleware passes the call on, or
    /// narrows the list. The default is [`Error::Unsupported`];
    /// `#[aw::hook]` implements it for a hook that does not, passing it on
    /// from middleware and listing the `setup(…)` presets' models from an
    /// end.
    async fn models(&self, next: &Next<Self>) -> Result<Vec<ModelInfo>> {
        let _ = next;
        Err(Error::Unsupported)
    }
}

/// The models the model stack below offers.
pub async fn models() -> Result<Vec<ModelInfo>> {
    host::models()
        .await
        .map(|models| models.into_iter().map(Into::into).collect())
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

    /// Passes the models call to the next model hook.
    pub async fn models(&self) -> Result<Vec<ModelInfo>> {
        models().await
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

    pub async fn models<H: Model + Init + 'static>() -> crate::Result<Vec<wit::ModelInfo>> {
        let hook = crate::init::instance::<H>()?;
        let models = hook.models(&Next::new()).await?;
        Ok(models.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::Model;
    use crate::{Error, Events, ModelInfo, Next, Request, Result};

    #[derive(serde::Deserialize)]
    struct Presets;

    #[crate::hook(setup(id = "a", label = "A", model = "model", models = ["m1", "m2"]))]
    impl Model for Presets {
        async fn complete(&self, _req: Request) -> Result<Events> {
            Ok(Events::new([]))
        }
    }

    #[derive(serde::Deserialize)]
    struct Plain;

    #[crate::hook]
    impl Model for Plain {
        async fn complete(&self, _req: Request) -> Result<Events> {
            Ok(Events::new([]))
        }
    }

    #[derive(serde::Deserialize)]
    struct Own;

    #[crate::hook(setup(id = "a", label = "A", model = "model", models = ["m1"]))]
    impl Model for Own {
        async fn complete(&self, _req: Request) -> Result<Events> {
            Ok(Events::new([]))
        }

        async fn models(&self) -> Result<Vec<ModelInfo>> {
            Ok(vec![ModelInfo::new("own")])
        }
    }

    #[test]
    fn an_end_without_models_lists_its_presets() {
        assert_eq!(
            block_on(Presets.models(&Next::new())),
            Ok(vec![ModelInfo::new("m1"), ModelInfo::new("m2")])
        );
        assert_eq!(block_on(Plain.models(&Next::new())), Err(Error::Unsupported));
        assert_eq!(block_on(Own.models(&Next::new())), Ok(vec![ModelInfo::new("own")]));
    }
}
