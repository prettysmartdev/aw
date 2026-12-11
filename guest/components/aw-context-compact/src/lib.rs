//! A context hook that keeps long conversations within the model's context:
//! once a request grows past `threshold` estimated tokens, the turns before
//! the last `keep_turns` are summarised by a model, and the summary takes
//! their place in this and every later request.
//!
//! The summary is kept in the session's state, so a replaced or restarted
//! hook finds it again; the conversation itself is never changed. Bind the
//! summariser to a cheaper model stack with `uses`:
//!
//! ```toml
//! [[hook]]
//! name = "compact"
//! kind = "context"
//! path = "components/aw_context_compact.wasm"
//! config = { threshold = 100000, keep_turns = 2 }
//! uses = { model = "summary" }
//!
//! [[hook]]
//! name = "haiku"
//! kind = "model"
//! stack = "summary"
//! path = "components/aw_model_anthropic.wasm"
//! config = { model = "claude-haiku-4-5", api_key = { env = "ANTHROPIC_API_KEY" } }
//! permissions = { http = ["api.anthropic.com:443"] }
//! ```

use aw::prelude::*;
use serde::{Deserialize, Serialize};

/// Where the summary is kept.
const SUMMARY: aw::State<Summary> = aw::State::new("compact.summary");

/// What the summariser is asked to do.
const INSTRUCTIONS: &str = "You summarise the earlier part of a conversation between a user and an AI \
coding assistant, so the assistant can continue without it. Keep the user's goals and instructions, \
decisions made, files and commands involved, what was changed, and what is still open. Write plain \
prose and short lists; leave out pleasantries. Answer with the summary only.";

/// How the start of the conversation is introduced in place of the turns
/// the summary covers.
const PREFIX: &str = "Summary of the earlier conversation:";

/// The most characters of one tool result the summariser reads.
const MAX_RESULT: usize = 2_000;

/// The hook's config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Compact {
    /// The estimated size of a request, in tokens of about four characters,
    /// above which older turns are summarised.
    #[serde(default = "default_threshold")]
    threshold: usize,
    /// How many of the latest user turns are always sent word for word.
    #[serde(default = "default_keep_turns")]
    keep_turns: usize,
}

fn default_threshold() -> usize {
    100_000
}

fn default_keep_turns() -> usize {
    2
}

/// The summary of the first `covered` messages of the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Summary {
    text: String,
    covered: usize,
}

#[aw::hook]
impl Context for Compact {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        let mut summary = SUMMARY.get()?.filter(|summary| summary.covered <= req.messages.len());
        if tokens(&with_summary(&req, summary.as_ref())) > self.threshold {
            let covered = summary.as_ref().map_or(0, |summary| summary.covered);
            let cut = cut(&req.messages, self.keep_turns);
            if cut > covered {
                let text = summarise(summary.as_ref(), &req.messages[covered..cut]).await?;
                aw::log!(info, "summarised {} earlier messages", cut - covered);
                let new = Summary { text, covered: cut };
                SUMMARY.set(&new)?;
                summary = Some(new);
            }
        }
        req.messages = with_summary(&req, summary.as_ref()).messages;
        Ok(req)
    }
}

/// `req` with the messages `summary` covers replaced by it.
fn with_summary(req: &Request, summary: Option<&Summary>) -> Request {
    let mut req = req.clone();
    if let Some(summary) = summary {
        let rest = req.messages.split_off(summary.covered);
        req.messages = std::iter::once(Message::user(format!("{PREFIX}\n\n{}", summary.text)))
            .chain(rest)
            .collect();
    }
    req
}

/// Where the kept turns start: the `keep` latest user messages and what
/// follows them, so a tool call is never parted from its result.
fn cut(messages: &[Message], keep: usize) -> usize {
    let turns: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == Role::User)
        .map(|(index, _)| index)
        .collect();
    match keep {
        0 => messages.len(),
        keep if keep >= turns.len() => 0,
        keep => turns[turns.len() - keep],
    }
}

/// The size of `req` in tokens, estimated at four characters each.
fn tokens(req: &Request) -> usize {
    let messages: usize = req.messages.iter().map(|message| transcript(message).len()).sum();
    let system: usize = req.system.iter().map(String::len).sum();
    let tools: usize = req
        .tools
        .iter()
        .map(|tool| tool.name.len() + tool.description.len() + tool.input_schema.len())
        .sum();
    (messages + system + tools) / 4
}

/// Asks the model stack for a summary of `previous` and `messages`.
async fn summarise(previous: Option<&Summary>, messages: &[Message]) -> aw::Result<String> {
    let mut text = String::new();
    if let Some(previous) = previous {
        text.push_str(&format!("{PREFIX}\n{}\n\n", previous.text));
    }
    text.push_str("The conversation:\n\n");
    for message in messages {
        text.push_str(&transcript(message));
        text.push('\n');
    }
    let mut req = Request::new(vec![Message::user(text)]);
    req.system = vec![INSTRUCTIONS.to_string()];
    let summary = aw::model::complete(req).await?.text().await?;
    if summary.trim().is_empty() {
        return Err(aw::Error::Backend(
            "the model answered the summary request with no text".to_string(),
        ));
    }
    Ok(summary.trim().to_string())
}

/// `message` as plain text for the summariser.
fn transcript(message: &Message) -> String {
    let role = match message.role {
        Role::System => "System",
        Role::User => "User",
        Role::Assistant => "Assistant",
        Role::Tool => "Tool",
    };
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(format!("{role}: {text}")),
            Part::ToolCall(call) => Some(format!("{role} called {}({})", call.name, call.arguments)),
            Part::ToolResult(result) => {
                let mut content: String = result.content.chars().take(MAX_RESULT).collect();
                if content.len() < result.content.len() {
                    content.push_str(" […]");
                }
                Some(format!("Result of the call: {content}"))
            }
            Part::Thinking(_) | Part::Blob(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(prompt: &str) -> Vec<Message> {
        vec![
            Message::user(prompt),
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall(ToolCall {
                    id: "1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                })],
            },
            Message::tool_results([ToolResult::ok("1", "x")]),
            Message {
                role: Role::Assistant,
                parts: vec![Part::Text("done".into())],
            },
        ]
    }

    #[test]
    fn cuts_fall_before_a_user_turn() {
        let messages: Vec<Message> = ["one", "two", "three"].into_iter().flat_map(turn).collect();
        assert_eq!(cut(&messages, 1), 8);
        assert_eq!(cut(&messages, 2), 4);
        assert_eq!(cut(&messages, 3), 0);
        assert_eq!(cut(&messages, 9), 0);
        assert_eq!(cut(&messages, 0), 12);
    }

    #[test]
    fn a_summary_replaces_what_it_covers() {
        let req = Request::new(["one", "two"].into_iter().flat_map(turn).collect());
        let summary = Summary {
            text: "The user said one.".into(),
            covered: 4,
        };
        let compacted = with_summary(&req, Some(&summary));
        assert_eq!(compacted.messages.len(), 5);
        assert_eq!(
            compacted.messages[0].text(),
            "Summary of the earlier conversation:\n\nThe user said one."
        );
        assert_eq!(compacted.messages[1].text(), "two");
        assert!(tokens(&compacted) < tokens(&req) + 20);
    }

    #[test]
    fn long_tool_results_are_shortened_for_the_summariser() {
        let message = Message::tool_results([ToolResult::ok("1", "a".repeat(MAX_RESULT * 2))]);
        let text = transcript(&message);
        assert!(text.ends_with(" […]") && text.len() < MAX_RESULT + 50);
    }
}
