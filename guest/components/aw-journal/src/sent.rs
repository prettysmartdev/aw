//! What the service has of the last model calls it accepted, so that the next
//! one sends only what is new, and the chain that names their messages.

use std::cell::RefCell;
use std::rc::Rc;

use aw::{Message, Part, Request, ToolSpec};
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

/// How many calls [`Accepted`] keeps: conversations that take turns in one
/// session each find their own last call among them.
const KEPT: usize = 4;

/// The last model calls the service accepted from this instance, the most
/// recent first.
#[derive(Default)]
pub(crate) struct Accepted(RefCell<Vec<Rc<ModelCall>>>);

/// What a model call is written against: the first `count` messages of
/// `call`, its `system` and its `tools`.
pub(crate) struct Base {
    pub(crate) call: Rc<ModelCall>,
    pub(crate) count: usize,
}

impl Accepted {
    /// The base for the call `key` of `req`: the call it has the most first
    /// messages in common with, the most recent of several. None when it has
    /// nothing in common with that one, `system` and `tools` included.
    pub(crate) fn base(&self, key: &str, req: &Request) -> Option<Base> {
        let mut calls = self.0.borrow_mut();
        let shared = calls.iter().rev().map(|call| (call.shared_with(&req.messages), call));
        let best = shared.max_by_key(|(count, _)| *count);
        let base = best.map(|(count, call)| Base {
            call: Rc::clone(call),
            count,
        });
        // From when this call is sent, the service may have it under `key` in
        // place of the one before, so no other call builds on that any more.
        calls.retain(|call| call.key != key);
        base.filter(|base| base.count > 0 || base.call.system == req.system || base.call.tools == req.tools)
    }

    /// Notes that the service accepted `call`.
    pub(crate) fn add(&self, call: ModelCall) {
        let mut calls = self.0.borrow_mut();
        calls.retain(|kept| kept.key != call.key);
        calls.insert(0, Rc::new(call));
        calls.truncate(KEPT);
    }
}

/// What the model call `key` asks. Calls share the messages one took from
/// the other.
pub(crate) struct ModelCall {
    key: String,
    pub(crate) system: Vec<String>,
    pub(crate) tools: Vec<ToolSpec>,
    messages: Vec<Rc<Sent>>,
}

impl ModelCall {
    /// The call `key` of `req`, with only the messages of `base` yet.
    pub(crate) fn after(key: &str, req: &Request, base: Option<&Base>) -> Self {
        let shared = base.map(|base| base.call.messages.iter().take(base.count));
        Self {
            key: key.to_string(),
            system: req.system.clone(),
            tools: req.tools.clone(),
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
    fn shared_with(&self, messages: &[Message]) -> usize {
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

    fn conversation(messages: &[Message]) -> ModelCall {
        let mut all = ModelCall::after("model/1", &Request::new(Vec::new()), None);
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

    /// The base of the call `key` with these messages and `system`, as
    /// `model/1+2`. The call counts as accepted, unless it is `refused`.
    fn ask(calls: &Accepted, key: &str, texts: &[&str], system: &str, refused: bool) -> String {
        let req = Request::new(texts.iter().copied().map(Message::user).collect())
            .with_system(system)
            .with_tool(ToolSpec::without_args(system, "A tool."));
        let base = calls.base(key, &req);
        let mut asked = ModelCall::after(key, &req, base.as_ref());
        for message in req.messages.iter().skip(asked.messages.len()) {
            asked.push(message, b"x");
        }
        if !refused {
            calls.add(asked);
        }
        base.map_or("nothing".to_string(), |base| {
            format!("{}+{}", base.call.key, base.count)
        })
    }

    #[test]
    fn the_base_is_the_kept_call_with_the_most_in_common() {
        let calls = Accepted::default();
        let mut number = 0;
        let mut next = |texts: &[&str], system: &str| {
            number += 1;
            ask(&calls, &format!("model/{number}"), texts, system, false)
        };
        assert_eq!(next(&["a"], "s"), "nothing");
        assert_eq!(next(&["x"], "t"), "nothing", "nor `system` or `tools`");
        assert_eq!(next(&["a", "b"], "s"), "model/1+1");
        assert_eq!(next(&["x", "y"], "t"), "model/2+1");
        assert_eq!(next(&["a", "c"], "s"), "model/3+1", "the most recent of two");
        assert_eq!(next(&["z"], "s"), "model/5+0", "for its `system` and `tools`");
        // Kept are 3 to 6.
        assert_eq!(next(&["x"], "t"), "model/4+1");
        assert_eq!(next(&["a", "b"], "s"), "model/5+1", "the third is gone");
    }

    /// The service replaces what it has for a key when the call is asked
    /// again, so nothing else may build on what it had.
    #[test]
    fn a_call_asked_again_is_a_base_for_itself_only() {
        let calls = Accepted::default();
        ask(&calls, "model/1", &["a"], "s", false);
        ask(&calls, "model/2", &["a", "b", "c"], "s", false);
        assert_eq!(ask(&calls, "model/2", &["a", "b", "d"], "s", true), "model/2+2");
        assert_eq!(ask(&calls, "model/3", &["a", "b", "c"], "s", true), "model/1+1");
        assert_eq!(ask(&calls, "model/2", &["a", "b", "d"], "s", false), "model/1+1");
        assert_eq!(ask(&calls, "model/3", &["a", "b", "c"], "s", true), "model/2+2");
    }
}
