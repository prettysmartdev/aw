//! Input hooks: where user turns come from.

use crate::bindings::aw::hooks::input as host;
use crate::{Message, Next, Result};

/// Produces user turns.
///
/// ```
/// use aw::prelude::*;
///
/// /// Reads messages from the terminal.
/// #[derive(serde::Deserialize)]
/// struct Prompt;
///
/// #[aw::hook]
/// impl Input for Prompt {
///     async fn next(&self) -> aw::Result<Option<Message>> {
///         Ok(aw::terminal::read_line("> ").await?.map(Message::user))
///     }
/// }
/// ```
pub trait Input {
    /// Returns the next user message, or `None` when the session should end.
    async fn next(&self, next: &Next<Self>) -> Result<Option<Message>>;
}

/// The next user message from the input stack, or `None` at the end.
pub async fn next() -> Result<Option<Message>> {
    Ok(host::next().await?.map(Into::into))
}

impl<H: Input + ?Sized> Next<H> {
    /// Asks the next input hook for a message.
    pub async fn next(&self) -> Result<Option<Message>> {
        next().await
    }
}

#[doc(hidden)]
pub mod export {
    use super::Input;
    use crate::bindings::types as wit;
    use crate::{Init, Next, Result};

    pub async fn next<H: Input + Init + 'static>() -> Result<Option<wit::Message>> {
        Ok(crate::init::instance::<H>()?.next(&Next::new()).await?.map(Into::into))
    }
}
