//! Driver hooks: the agent loop itself.

use crate::Result;

/// The agent loop. Exactly one driver runs per session; it calls the other
/// hooks through [`crate::input`], [`crate::context`], [`crate::model`],
/// [`crate::output`], [`crate::gate`], [`crate::tools`] and
/// [`crate::lifecycle`].
///
/// ```
/// use aw::prelude::*;
///
/// /// Answers one message and ends.
/// #[derive(serde::Deserialize)]
/// struct Once;
///
/// #[aw::hook]
/// impl Driver for Once {
///     async fn run(&self) -> aw::Result<()> {
///         if let Some(message) = aw::input::next().await? {
///             let events = aw::model::complete(Request::new(vec![message])).await?;
///             aw::output::render(events).await?;
///         }
///         Ok(())
///     }
/// }
/// ```
pub trait Driver {
    /// Runs the session to completion.
    async fn run(&self) -> Result<()>;
}

#[doc(hidden)]
pub mod export {
    use super::Driver;
    use crate::{Init, Result};

    pub async fn run<H: Driver + Init + 'static>() -> Result<()> {
        crate::init::instance::<H>()?.run().await
    }
}
