//! The conversation before this run, as the service gives it: the messages
//! each request starts with.

use aw::{Message, Part, Role, ToolResult};

/// What a tool call at the end of the history is answered with when it has
/// no result: what `aw::driver::close_dangling_calls` gives it in a session
/// carried on with `aw --resume`.
const UNFINISHED: &str = "not run: the session ended before this call finished";

/// Adds a result for each call of the last assistant message that has none,
/// when nothing but tool results follows that message. Model providers
/// refuse a conversation in which a tool call has no result.
pub(crate) fn close(messages: &mut Vec<Message>) {
    let unfinished = unfinished(messages);
    if !unfinished.is_empty() {
        messages.push(Message::tool_results(unfinished));
    }
}

fn unfinished(messages: &[Message]) -> Vec<ToolResult> {
    let Some(asked) = messages.iter().rposition(|message| message.role != Role::Tool) else {
        return Vec::new();
    };
    let (asked, answers) = (&messages[asked], &messages[asked + 1..]);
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
            Part::ToolCall(call) if !answered(&call.id) => Some(ToolResult::error(&call.id, UNFINISHED)),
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
    fn added(messages: &[Message]) -> Vec<Message> {
        let mut closed = messages.to_vec();
        close(&mut closed);
        assert_eq!(closed[..messages.len()], *messages);
        closed.split_off(messages.len())
    }

    #[test]
    fn unfinished_calls_at_the_end_get_a_failed_result() {
        let failed = |ids: &[&str]| {
            let results = ids.iter().map(|id| ToolResult::error(*id, UNFINISHED));
            vec![Message::tool_results(results.collect::<Vec<_>>())]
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
            assert_eq!(added(&messages), []);
        }
    }
}
