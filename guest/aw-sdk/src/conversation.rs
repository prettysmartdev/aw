//! [`Conversation`]: the session's messages, kept in `aw:host/state` so any
//! hook can be replaced mid-session without losing them.

use crate::Result;
use crate::state::{State, keys};
use crate::types::Message;

/// The prefix of the keys messages are stored under, one key per message.
const PREFIX: &str = "conversation.";

/// A read-only view of the conversation so far, oldest message first.
///
/// The driver records each message with [`Conversation::append`]; other hooks
/// read it, for example to build a summary.
///
/// ```no_run
/// let conversation = aw::Conversation::load()?;
/// for message in conversation.messages() {
///     aw::log!(debug, "{:?}: {}", message.role, message.text());
/// }
/// # Ok::<(), aw::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    messages: Vec<Message>,
}

impl Conversation {
    /// Reads the conversation from the session's state.
    pub fn load() -> Result<Self> {
        let mut messages = Vec::new();
        for key in keys(PREFIX)? {
            if let Some(message) = State::<Message>::with_key(key).get()? {
                messages.push(message);
            }
        }
        Ok(Self { messages })
    }

    /// Adds `message` to the end of the conversation in the session's state.
    pub fn append(message: &Message) -> Result<()> {
        let index = keys(PREFIX)?.len();
        State::with_key(key(index)).set(message)
    }

    /// The messages, oldest first.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The messages, oldest first, owned.
    pub fn into_messages(self) -> Vec<Message> {
        self.messages
    }

    /// The most recent message.
    pub fn last(&self) -> Option<&Message> {
        self.messages.last()
    }
}

/// The key of the message at `index`, padded so keys sort in order.
fn key(index: usize) -> String {
    format!("{PREFIX}{index:08}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_sort_in_message_order() {
        assert_eq!(key(7), "conversation.00000007");
        assert!(key(9) < key(10));
    }
}
