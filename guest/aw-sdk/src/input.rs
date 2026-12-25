//! Input hooks: where user turns come from, and the messages the user sends
//! while a turn runs.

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
///
/// An input hook that queues what the user sends during a turn also
/// implements [`take_waiting`](Input::take_waiting) and
/// [`waiting`](Input::waiting), so the driver can take those messages into
/// the running turn. Neither is a turn boundary. A hook that implements
/// neither doesn't queue: the driver gets each message from `next`, one turn
/// each. On middleware (a hook whose `next` takes `next`), `#[aw::hook]`
/// passes both calls on unless the hook implements them.
pub trait Input {
    /// Returns the next user message, or `None` when the session should end.
    async fn next(&self, next: &Next<Self>) -> Result<Option<Message>>;

    /// Takes the user messages already waiting, without waiting for more.
    /// It is not a turn boundary, so a slash command must stay queued, with
    /// everything after it, for `next` to dispatch. The default takes
    /// nothing: the hook doesn't queue.
    async fn take_waiting(&self, next: &Next<Self>) -> Result<Vec<Message>> {
        let _ = next;
        Ok(Vec::new())
    }

    /// Completes when [`take_waiting`](Input::take_waiting) would return at
    /// least one message. The default never completes: the hook doesn't
    /// queue.
    async fn waiting(&self, next: &Next<Self>) -> Result<()> {
        let _ = next;
        std::future::pending().await
    }
}

/// The next user message from the input stack, or `None` at the end. A
/// driver's call is the turn boundary: run-time setting changes and reloads
/// apply when it returns.
pub async fn next() -> Result<Option<Message>> {
    Ok(host::next().await?.map(Into::into))
}

/// The user messages already waiting in the input stack, sent while the
/// turn runs, without waiting for more. Empty when nothing waits or the
/// input hook doesn't queue. It is not a turn boundary: no setting change or
/// reload applies, and slash commands stay queued for [`next`].
///
/// A driver calls it to take the messages into the running turn, for
/// example between tool steps:
///
/// ```no_run
/// # async fn step(conversation: &mut Vec<aw::Message>) -> aw::Result<()> {
/// conversation.extend(aw::input::take_waiting().await?);
/// # Ok(())
/// # }
/// ```
pub async fn take_waiting() -> Result<Vec<Message>> {
    Ok(host::take_waiting().await?.into_iter().map(Into::into).collect())
}

/// Completes when [`take_waiting`] would return at least one message. When
/// the input hook doesn't queue it never completes, so race it against
/// other work rather than awaiting it alone. It is not a turn boundary.
pub async fn waiting() -> Result<()> {
    host::waiting().await
}

impl<H: Input + ?Sized> Next<H> {
    /// Asks the next input hook for a message.
    pub async fn next(&self) -> Result<Option<Message>> {
        next().await
    }

    /// Asks the next input hook for the messages already waiting.
    pub async fn take_waiting(&self) -> Result<Vec<Message>> {
        take_waiting().await
    }

    /// Completes when the next input hook has messages waiting.
    pub async fn waiting(&self) -> Result<()> {
        waiting().await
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

    pub async fn take_waiting<H: Input + Init + 'static>() -> Result<Vec<wit::Message>> {
        let messages = crate::init::instance::<H>()?.take_waiting(&Next::new()).await?;
        Ok(messages.into_iter().map(Into::into).collect())
    }

    pub async fn waiting<H: Input + Init + 'static>() -> Result<()> {
        crate::init::instance::<H>()?.waiting(&Next::new()).await
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use futures::executor::block_on;

    use super::Input;
    use crate::{Message, Next, Result};

    #[derive(serde::Deserialize)]
    struct End;

    #[crate::hook]
    impl Input for End {
        async fn next(&self) -> Result<Option<Message>> {
            Ok(None)
        }
    }

    #[derive(serde::Deserialize)]
    struct Own;

    #[crate::hook]
    impl Input for Own {
        async fn next(&self, next: &Next<Self>) -> Result<Option<Message>> {
            next.next().await
        }

        async fn take_waiting(&self) -> Result<Vec<Message>> {
            Ok(vec![Message::user("own")])
        }
    }

    #[test]
    fn an_end_that_does_not_queue_has_nothing_waiting() {
        assert_eq!(block_on(End.take_waiting(&Next::new())), Ok(Vec::new()));
        assert_eq!(End.waiting(&Next::new()).now_or_never(), None);
    }

    #[test]
    fn middleware_keeps_the_take_waiting_it_implements() {
        assert_eq!(block_on(Own.take_waiting(&Next::new())), Ok(vec![Message::user("own")]));
    }
}
