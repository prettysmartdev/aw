//! The conversation before this run, as the service gives it: the messages
//! each request starts with.

use std::rc::Rc;

use aw::{Message, Part, Role, ToolResult};

use crate::UNKNOWN;
use crate::sent::Conversation;

/// The conversation before this run.
#[derive(Clone)]
pub(crate) struct Earlier {
    /// What the service gave, which a model call can build on.
    pub(crate) given: Rc<Conversation>,
    /// What this component adds: the service does not have it.
    closing: Option<Message>,
}

impl Earlier {
    pub(crate) fn new(given: Conversation) -> Self {
        let messages: Vec<&Message> = given.iter().map(|(message, _)| message).collect();
        Self {
            closing: closing(&messages),
            given: Rc::new(given),
        }
    }

    /// The messages each request starts with.
    pub(crate) fn messages(&self) -> impl Iterator<Item = &Message> {
        self.given.iter().map(|(message, _)| message).chain(&self.closing)
    }
}

/// A result for each call of the last assistant message that has none, when
/// nothing but tool results follows that message. Model providers refuse a
/// conversation in which a tool call has no result.
///
/// The service should have given it: it knows which of the calls began. Here
/// each of them may have, so the model is told to check.
fn closing(messages: &[&Message]) -> Option<Message> {
    let unfinished = unfinished(messages);
    (!unfinished.is_empty()).then(|| Message::tool_results(unfinished))
}

fn unfinished(messages: &[&Message]) -> Vec<ToolResult> {
    let Some(asked) = messages.iter().rposition(|message| message.role != Role::Tool) else {
        return Vec::new();
    };
    let (asked, answers) = (messages[asked], &messages[asked + 1..]);
    if asked.role != Role::Assistant {
        return Vec::new();
    }
    let answered = |id: &str| {
        let mut parts = answers.iter().flat_map(|message| &message.parts);
        parts.any(|part| matches!(part, Part::ToolResult(result) if result.call_id == id))
    };
    asked
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::ToolCall(call) if !answered(&call.id) => Some(ToolResult::error(&call.id, UNKNOWN)),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use aw::ToolCall;

    use super::*;

    fn asks(ids: &[&str]) -> Message {
        let calls = ids.iter().map(|id| Part::ToolCall(ToolCall::new(*id, "t", "{}")));
        Message::new(Role::Assistant, calls.collect())
    }

    fn answers(id: &str) -> Message {
        Message::tool_results([ToolResult::ok(id, "done")])
    }

    /// What closing `messages` adds.
    fn added(messages: &[Message]) -> Option<Message> {
        closing(&messages.iter().collect::<Vec<_>>())
    }

    #[test]
    fn unfinished_calls_at_the_end_get_a_failed_result() {
        let failed = |ids: &[&str]| {
            let results = ids.iter().map(|id| ToolResult::error(*id, UNKNOWN));
            Some(Message::tool_results(results.collect::<Vec<_>>()))
        };
        let user = Message::user("go");
        assert_eq!(added(&[user.clone(), asks(&["a"])]), failed(&["a"]));
        assert_eq!(
            added(&[user, asks(&["a", "b", "c"]), answers("b")]),
            failed(&["a", "c"])
        );
    }

    #[test]
    fn a_finished_history_stays_as_it_is() {
        for messages in [
            vec![],
            vec![Message::user("go")],
            vec![Message::user("go"), Message::assistant("Done.")],
            vec![asks(&["a"]), answers("a")],
            // Not at the end, so it is not this run's to judge.
            vec![asks(&["a"]), Message::user("go on")],
            vec![answers("a")],
        ] {
            assert_eq!(added(&messages), None);
        }
    }
}
