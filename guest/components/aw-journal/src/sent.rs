//! What the service has of the conversation, so that a model call sends only
//! what is new: the messages of the last model call it accepted, and the
//! chain that names them.

use std::rc::Rc;

use aw::{Message, Part};
use sha2::{Digest, Sha256};

/// The chain over some messages: 32 zero bytes over none, and with each
/// message the SHA-256 of the chain before it and of the SHA-256 of the
/// message's bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Chain([u8; 32]);

impl Chain {
    /// The chain with one more message, written as `message`.
    pub(crate) fn then(self, message: &[u8]) -> Self {
        let both = Sha256::new().chain_update(self.0).chain_update(Sha256::digest(message));
        Self(both.finalize().into())
    }

    pub(crate) fn hex(self) -> String {
        hex(&self.0)
    }
}

/// `bytes` in lowercase hex.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A message of a model call.
struct Sent {
    message: Message,
    /// The chain up to this message, as it was written.
    chain: Chain,
}

/// The conversation of the model call `key`. Calls share the messages they
/// have in common.
pub(crate) struct Conversation {
    key: String,
    messages: Vec<Rc<Sent>>,
}

impl Conversation {
    /// The conversation of the call `key` that starts with the first `count`
    /// messages of `base`.
    pub(crate) fn after(key: &str, base: Option<&Self>, count: usize) -> Self {
        let shared = base.map(|base| base.messages.iter().take(count));
        Self {
            key: key.to_string(),
            messages: shared.into_iter().flatten().cloned().collect(),
        }
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// The chain over all messages.
    pub(crate) fn chain(&self) -> Chain {
        self.messages.last().map(|sent| sent.chain).unwrap_or_default()
    }

    /// Adds `message`, which is written as `bytes`.
    pub(crate) fn push(&mut self, message: &Message, bytes: &[u8]) {
        let chain = self.chain().then(bytes);
        let message = message.clone();
        self.messages.push(Rc::new(Sent { message, chain }));
    }

    /// How many of the first messages are also the first of `messages`.
    pub(crate) fn shared_with(&self, messages: &[Message]) -> usize {
        let pairs = self.messages.iter().zip(messages);
        pairs.take_while(|(sent, message)| same(&sent.message, message)).count()
    }
}

/// Whether the model is told the same: the `status` of a tool result is not
/// part of a message.
fn same(one: &Message, other: &Message) -> bool {
    one.role == other.role
        && one.parts.len() == other.parts.len()
        && one.parts.iter().zip(&other.parts).all(|pair| match pair {
            (Part::ToolResult(one), Part::ToolResult(other)) => {
                one.call_id == other.call_id
                    && one.is_error == other.is_error
                    && one.ext == other.ext
                    && one.content == other.content
            }
            (one, other) => one == other,
        })
}

#[cfg(test)]
mod tests {
    use aw::ToolResult;

    use super::*;

    #[test]
    fn the_chain_is_the_one_the_protocol_describes() {
        assert_eq!(Chain::default().hex(), "0".repeat(64));
        // From python3, with h = lambda b: hashlib.sha256(b).digest():
        // one = h(bytes(32) + h(b"a")), two = h(one + h(b"b")).
        let one = Chain::default().then(b"a");
        assert_eq!(
            one.hex(),
            "8c374a53782642f7514d087d26a3e733f1b806009a03e04a43b288ef2fa9f9c0"
        );
        assert_eq!(
            one.then(b"b").hex(),
            "153d5381929b50792d3b22ae9596544af3b0e4805be1555a595e6d2a2734933f"
        );
    }

    fn conversation(messages: &[Message]) -> Conversation {
        let mut all = Conversation::after("model/1", None, 0);
        for message in messages {
            all.push(message, b"x");
        }
        all
    }

    #[test]
    fn what_two_calls_share_ends_at_the_first_message_that_differs() {
        let [a, b, c] = ["a", "b", "c"].map(Message::user);
        let sent = conversation(&[a.clone(), b.clone()]);
        let shared = |messages: &[&Message]| {
            let messages: Vec<Message> = messages.iter().copied().cloned().collect();
            sent.shared_with(&messages)
        };
        assert_eq!(shared(&[&a, &b, &c]), 2);
        assert_eq!(shared(&[&a, &b]), 2);
        assert_eq!(shared(&[&a]), 1);
        assert_eq!(shared(&[&a, &c, &b]), 1);
        assert_eq!(shared(&[&b, &a]), 0);
        assert_eq!(shared(&[]), 0);
    }

    fn says(text: &str) -> ToolResult {
        ToolResult::new("c", vec![aw::ResultPart::Text(text.into())])
    }

    #[test]
    fn a_status_does_not_make_a_message_another_one() {
        let result = says("ok").with_ext("k", "1");
        let sent = conversation(&[Message::tool_results([result.clone()])]);
        let shared = |result: ToolResult| sent.shared_with(&[Message::tool_results([result])]);
        assert_eq!(shared(result.clone().with_status("exit 0, replayed")), 1);
        let mut failed = result.clone();
        failed.is_error = true;
        for other in [failed, result.with_ext("l", "2"), says("no")] {
            assert_eq!(shared(other), 0);
        }
    }
}
