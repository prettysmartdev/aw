//! What the service has of the model calls it accepted and of the history it
//! gave, so that the next call sends only what is new, and the chain that names
//! their messages.
//!
//! The messages themselves are kept, not only their hashes: to find what a
//! call has in common with an earlier one by hash, all of its messages would
//! have to be written and hashed again each time, which is the cost this
//! avoids. Calls share the messages they have in common.

use std::cell::RefCell;
use std::rc::Rc;

use aw::{Message, Part, ToolResult, ToolSpec};
use serde_json::value::RawValue;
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

/// A message of a model call or of the history.
struct Sent {
    message: Message,
    written: Written,
    /// The chain up to this message, as it was written.
    chain: Chain,
}

/// How a message was written. It is written that way again, so that it stays
/// the same message.
pub(crate) enum Written {
    /// By this component. For each tool result in the message, the key of the
    /// stored result it was named by.
    Here(Vec<Option<String>>),
    /// By the service, as a message of the history: these are its bytes.
    Given(Rc<RawValue>),
}

/// How many conversations, and how many values of `system` and `tools`,
/// [`Accepted`] keeps: conversations that take turns in one session each find
/// their own among them.
const KEPT: usize = 4;

/// What the service has of the model calls of this instance it accepted. The
/// most recent is first.
#[derive(Default)]
pub(crate) struct Accepted {
    calls: RefCell<Vec<ModelCall>>,
    system: Values<Vec<String>>,
    tools: Values<Vec<ToolSpec>>,
}

/// The last values of `system` or `tools`.
type Values<T> = RefCell<Vec<Rc<Named<T>>>>;

/// A `system` or `tools`, and the SHA-256 of what it is written as.
pub(crate) struct Named<T> {
    pub(crate) value: T,
    pub(crate) sha256: String,
}

impl Accepted {
    /// The first of `messages`, as many as one accepted call, or the
    /// `history` this run has, began with.
    pub(crate) fn base(&self, messages: &[Message], history: Option<&Conversation>) -> Conversation {
        let calls = self.calls.borrow();
        let known = history.into_iter().chain(calls.iter().map(|call| &call.messages));
        let shared = known.map(|known| (known.shared_with(messages), known));
        let longest = shared.max_by_key(|(count, _)| *count);
        let sent = longest.map(|(count, known)| known.0.iter().take(count).cloned());
        Conversation(sent.into_iter().flatten().collect())
    }

    pub(crate) fn system(&self, system: &[String]) -> Option<Rc<Named<Vec<String>>>> {
        self.system.borrow().iter().find(|named| named.value == system).cloned()
    }

    pub(crate) fn tools(&self, tools: &[ToolSpec]) -> Option<Rc<Named<Vec<ToolSpec>>>> {
        self.tools.borrow().iter().find(|named| named.value == tools).cloned()
    }

    /// Notes that the service accepted `call`. It takes the place of the
    /// calls it continues, whose messages it has too.
    pub(crate) fn add(&self, call: ModelCall) {
        keep(&self.system, &call.system);
        keep(&self.tools, &call.tools);
        let mut calls = self.calls.borrow_mut();
        calls.retain(|kept| !call.messages.continues(&kept.messages));
        calls.insert(0, call);
        calls.truncate(KEPT);
    }
}

/// Puts `named` first among `values`.
fn keep<T>(values: &Values<T>, named: &Rc<Named<T>>) {
    let mut values = values.borrow_mut();
    values.retain(|kept| kept.sha256 != named.sha256);
    values.insert(0, Rc::clone(named));
    values.truncate(KEPT);
}

/// What a model call asks, as far as a later one can leave it out.
pub(crate) struct ModelCall {
    pub(crate) system: Rc<Named<Vec<String>>>,
    pub(crate) tools: Rc<Named<Vec<ToolSpec>>>,
    pub(crate) messages: Conversation,
}

/// The messages of a model call, or the history.
#[derive(Default)]
pub(crate) struct Conversation(Vec<Rc<Sent>>);

impl Conversation {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Each message, with how it was written.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Message, &Written)> {
        self.0.iter().map(|sent| (&sent.message, &sent.written))
    }

    /// The bytes the service gave a message equal to `message` in, when this
    /// is the history. The first of several, so that it is always the same.
    pub(crate) fn given(&self, message: &Message) -> Option<Rc<RawValue>> {
        self.0.iter().find_map(|sent| match &sent.written {
            Written::Given(bytes) if same(&sent.message, message) => Some(Rc::clone(bytes)),
            _ => None,
        })
    }

    /// Whether one of the messages has a result equal to `result`.
    pub(crate) fn has_result(&self, result: &ToolResult) -> bool {
        let mut parts = self.0.iter().flat_map(|sent| &sent.message.parts);
        parts.any(|part| matches!(part, Part::ToolResult(other) if same_result(other, result)))
    }

    /// The chain over all messages.
    pub(crate) fn chain(&self) -> Chain {
        self.0.last().map(|sent| sent.chain).unwrap_or_default()
    }

    /// Adds `message`, whose bytes are `json`.
    pub(crate) fn push(&mut self, message: Message, written: Written, json: &RawValue) {
        let chain = self.chain().then(json.get().as_bytes());
        self.0.push(Rc::new(Sent {
            message,
            written,
            chain,
        }));
    }

    /// Whether it begins with all of `other`.
    fn continues(&self, other: &Self) -> bool {
        let last = other.len().checked_sub(1);
        last.is_none_or(|last| self.0.get(last).is_some_and(|sent| sent.chain == other.chain()))
    }

    /// How many of the first messages are also the first of `messages`.
    fn shared_with(&self, messages: &[Message]) -> usize {
        let pairs = self.0.iter().zip(messages);
        pairs.take_while(|(sent, message)| same(&sent.message, message)).count()
    }
}

/// Whether the model is told the same: the `status` of a tool result is not
/// part of a message.
fn same(one: &Message, other: &Message) -> bool {
    one.role == other.role
        && one.parts.len() == other.parts.len()
        && one.parts.iter().zip(&other.parts).all(|pair| match pair {
            (Part::ToolResult(one), Part::ToolResult(other)) => same_result(one, other),
            (one, other) => one == other,
        })
}

fn same_result(one: &ToolResult, other: &ToolResult) -> bool {
    one.call_id == other.call_id
        && one.is_error == other.is_error
        && one.ext == other.ext
        && one.content == other.content
}

#[cfg(test)]
mod tests {
    use serde_json::value::to_raw_value;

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
        let mut all = Conversation::default();
        for message in messages {
            let json = to_raw_value(&format!("{message:?}")).unwrap();
            all.push(message.clone(), Written::Here(Vec::new()), &json);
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

    fn users(texts: &[&str]) -> Vec<Message> {
        texts.iter().copied().map(Message::user).collect()
    }

    fn accept(calls: &Accepted, texts: &[&str], system: &str) {
        let named = |value: Vec<String>| Named {
            value,
            sha256: system.to_string(),
        };
        calls.add(ModelCall {
            system: Rc::new(named(vec![system.to_string()])),
            tools: Rc::new(Named {
                value: Vec::new(),
                sha256: String::new(),
            }),
            messages: conversation(&users(texts)),
        });
    }

    #[test]
    fn the_base_is_the_longest_beginning_of_a_kept_call() {
        let calls = Accepted::default();
        let base = |texts: &[&str]| {
            let base = calls.base(&users(texts), None);
            assert_eq!(base.chain(), conversation(&users(&texts[..base.len()])).chain());
            base.len()
        };
        assert_eq!(base(&["a"]), 0);
        accept(&calls, &["a", "b", "c"], "s");
        accept(&calls, &["x"], "s");
        assert_eq!(base(&["a", "b", "d"]), 2);
        assert_eq!(base(&["a", "b", "c", "d"]), 3);
        assert_eq!(base(&["x", "y"]), 1);
        assert_eq!(base(&["z"]), 0);
    }

    /// Of a conversation that grows, only the last call is kept, so it does
    /// not push the others out.
    #[test]
    fn a_call_takes_the_place_of_those_it_continues() {
        let calls = Accepted::default();
        accept(&calls, &["side"], "s");
        let mut main = Vec::new();
        for _ in 0..10 {
            main.push("main");
            accept(&calls, &main, "s");
        }
        // The same once more, one that was cut, and none at all.
        accept(&calls, &main, "s");
        assert_eq!(calls.calls.borrow().len(), 2);
        accept(&calls, &main[..5], "s");
        accept(&calls, &[], "s");
        assert_eq!(calls.calls.borrow().len(), 4);
        assert_eq!(calls.base(&users(&main), None).len(), 10);
        assert_eq!(calls.base(&users(&["side"]), None).len(), 1);
        for other in ["1", "2", "3", "4"] {
            accept(&calls, &[other], "s");
        }
        assert_eq!(calls.calls.borrow().len(), KEPT);
        assert_eq!(
            calls.base(&users(&["side"]), None).len(),
            0,
            "a fifth pushes the first out"
        );
    }

    /// The history of these texts, each written as `<text> <n>`.
    fn history(texts: &[&str]) -> Conversation {
        let mut all = Conversation::default();
        for (n, text) in texts.iter().enumerate() {
            let json: Rc<RawValue> = to_raw_value(&format!("{text} {n}")).unwrap().into();
            all.push(Message::user(*text), Written::Given(Rc::clone(&json)), &json);
        }
        all
    }

    #[test]
    fn the_history_is_a_base_as_long_as_the_instance_lives() {
        let (given, calls) = (history(&["a", "b"]), Accepted::default());
        let base = |texts: &[&str]| {
            let base = calls.base(&users(texts), Some(&given));
            (base.len(), base.chain())
        };
        assert_eq!(base(&["a", "b", "c"]), (2, given.chain()));
        for other in ["1", "2", "3", "4", "5"] {
            accept(&calls, &[other], "s");
        }
        assert_eq!(base(&["a", "b", "c"]), (2, given.chain()));
        assert_eq!(base(&["a", "c"]), (1, history(&["a"]).chain()));
        assert_eq!(base(&["b"]).0, 0);
    }

    #[test]
    fn a_message_of_the_history_is_found_with_its_bytes() {
        let given = history(&["a", "b", "a"]);
        let bytes = |text: &str| given.given(&Message::user(text)).map(|json| json.get().to_string());
        assert_eq!(bytes("a").as_deref(), Some("\"a 0\""), "the first of two");
        assert_eq!(bytes("b").as_deref(), Some("\"b 1\""));
        assert_eq!(bytes("c"), None);
        assert!(conversation(&users(&["a"])).given(&Message::user("a")).is_none());
    }

    #[test]
    fn the_last_values_of_the_system_prompt_are_kept() {
        let calls = Accepted::default();
        let has = |system: &str| calls.system(&[system.to_string()]).map(|named| named.sha256.clone());
        for system in ["1", "2", "3", "4", "1", "5"] {
            assert!(system == "1" || has(system).is_none());
            accept(&calls, &["a"], system);
            assert_eq!(has(system).as_deref(), Some(system));
        }
        assert_eq!(has("2"), None);
        assert!(["3", "4", "1", "5"].into_iter().all(|system| has(system).is_some()));
    }
}
