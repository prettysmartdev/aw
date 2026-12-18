//! The default gate: asks the user before each tool call, with one keypress:
//! yes, no, or always for that tool for the rest of the session. Enter takes
//! no. Tools named in the `allow` config run without asking:
//!
//! ```toml
//! [[hook]]
//! name = "gate"
//! kind = "gate"
//! path = "components/aw_gate_ask.wasm"
//! config = { allow = ["read_file", "list_dir"] }
//! ```

use std::collections::BTreeSet;

use aw::display::{CallView, Limits};
use aw::prelude::*;
use aw::{State, prompt};
use serde::Deserialize;

/// The tools the user allowed for the rest of the session, in this hook's
/// own state, which no other hook can read or change.
const ALWAYS: State<BTreeSet<String>> = State::new("always");

/// The gate's config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Ask {
    /// Tools that run without asking.
    #[serde(default)]
    allow: BTreeSet<String>,
}

#[aw::hook]
impl Gate for Ask {
    async fn check(&self, request: CheckRequest) -> aw::Result<Decision> {
        let call = request.call;
        if self.allow.contains(&call.name) || ALWAYS.get()?.is_some_and(|tools| tools.contains(&call.name)) {
            return Ok(Decision::Allow(call));
        }
        let answer = prompt::ask(approval_question(&call, request.origin)).await?;
        match answer.as_str() {
            "y" => Ok(Decision::Allow(call)),
            "a" => {
                ALWAYS.update(|tools| {
                    tools.insert(call.name.clone());
                })?;
                Ok(Decision::Allow(call))
            }
            _ => Ok(Decision::Deny("the user said no".to_string())),
        }
    }
}

fn approval_question(call: &ToolCall, origin: Option<String>) -> Question {
    let view = CallView::new(call);
    let mut text = format!("Allow {}?", view.name());
    for line in view.lines(&Limits::PROMPT) {
        text.push_str("\n  ");
        text.push_str(&line);
    }
    let mut question = Question::new(text)
        .choice("y", "yes")
        .choice("n", "no")
        .choice("a", "always this session")
        .default_choice("n")
        .with_tool_call(call);
    if let Some(origin) = origin {
        question = question.source(origin);
    }
    question
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_tool_lists_each_argument() {
        let call = ToolCall::new("1", "read_file", r#"{"path":"notes.txt","range":{"start":1,"end":3}}"#);
        let question = approval_question(&call, Some("caller".into()));
        assert_eq!(
            question.text,
            "Allow read_file?\n  path = \"notes.txt\"\n  range = {\"start\": 1, \"end\": 3}"
        );
        assert_eq!(question.source.as_deref(), Some("caller"));
        assert_eq!(question.default_key.as_deref(), Some("n"));
        let keys: Vec<_> = question.choices.iter().map(|choice| choice.key.as_str()).collect();
        assert_eq!(keys, ["y", "n", "a"]);
        assert_eq!(question.tool_call(), Some(call));
    }

    #[test]
    fn program_tool_quotes_each_argument() {
        let call = ToolCall::new("1", "gh", r#"{"args":["issue","list","needs triage","it's open",""]}"#);
        assert_eq!(
            approval_question(&call, None).text,
            "Allow gh?\n  gh issue list 'needs triage' 'it'\\''s open' ''"
        );
    }

    #[test]
    fn shell_tool_shows_the_command() {
        let call = ToolCall::new(
            "1",
            "shell",
            r#"{"command":"printf '%s' \"hello world\"\nprintf 'done'"}"#,
        );
        assert_eq!(
            approval_question(&call, None).text,
            "Allow shell?\n  | printf '%s' \"hello world\"\n  | printf 'done'"
        );
    }

    #[test]
    fn long_values_are_truncated_and_the_full_value_can_be_expanded() {
        let content = format!("{} end of file", "long line ".repeat(420));
        let call = ToolCall::new("1", "write_file", format!(r#"{{"content":"{content}"}}"#));
        let question = approval_question(&call, None);
        assert!(question.text.ends_with("…\" (4.1 KB, truncated)"));
        assert!(!question.text.contains("end of file"));
        let expanded = question.tool_call().expect("tool call for expansion");
        let view = CallView::new(&expanded);
        assert!(view.is_cut(&Limits::PROMPT));
        assert_eq!(view.full(), [format!(r#"content = "{content}""#)]);
    }

    #[test]
    fn tool_name_and_argument_controls_are_escaped() {
        let call = ToolCall::new("1", "write\u{1b}[2J", r#"{"path\r":"a\n\u001b[31m\r\b\u202e"}"#);
        assert_eq!(
            approval_question(&call, None).text,
            "Allow write\\e[2J?\n  \"path\\r\" = \"a\\n\\e[31m\\r\\x08\\u{202e}\""
        );
    }

    #[test]
    fn tool_without_arguments_shows_the_name_alone() {
        let call = ToolCall::new("1", "list_models", "{}");
        assert_eq!(approval_question(&call, None).text, "Allow list_models?");
    }
}
