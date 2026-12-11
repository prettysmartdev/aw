//! [`Conversation`]: the session's messages, which the host keeps in
//! `aw:host/conversation` so any hook can be replaced mid-session without
//! losing them.

use crate::bindings::aw::host::conversation as host;
use crate::types::Message;
use crate::{Error, Result};

/// The conversation so far, oldest message first.
///
/// Every hook may read it. The driver records each message with
/// [`Conversation::append`]; any other hook needs `conversation = "write"`
/// in its manifest permissions to append or [`Conversation::replace`], and
/// asks for it with `#[aw::hook(permissions(conversation = "write"))]`.
///
/// ```no_run
/// let conversation = aw::Conversation::load();
/// for message in conversation.messages() {
///     aw::log!(debug, "{:?}: {}", message.role, message.text());
/// }
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    messages: Vec<Message>,
}

impl Conversation {
    /// Reads the whole conversation.
    pub fn load() -> Self {
        Self {
            messages: host::messages().into_iter().map(Into::into).collect(),
        }
    }

    /// How many messages there are, without reading them.
    pub fn length() -> usize {
        usize::try_from(host::length()).unwrap_or(usize::MAX)
    }

    /// The last `count` messages, oldest first: all of them when there are
    /// fewer.
    pub fn tail(count: usize) -> Vec<Message> {
        let tail = host::tail(u32::try_from(count).unwrap_or(u32::MAX));
        tail.into_iter().map(Into::into).collect()
    }

    /// Adds `message` after the last message.
    pub fn append(message: &Message) -> Result<()> {
        host::append(&message.clone().into()).map_err(write_error)
    }

    /// Replaces every message with `messages`, for compaction or undo.
    /// Messages appended later follow them.
    pub fn replace(messages: &[Message]) -> Result<()> {
        let messages: Vec<_> = messages.iter().cloned().map(Into::into).collect();
        host::replace(&messages).map_err(write_error)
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

fn write_error(error: host::Error) -> Error {
    match error {
        host::Error::Denied(message) => Error::Denied(message),
        host::Error::Storage(message) => Error::Backend(format!("the conversation could not be saved: {message}")),
    }
}
