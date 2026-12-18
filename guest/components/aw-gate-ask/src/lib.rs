//! The default gate: asks the user before each tool call, with one keypress:
//! yes or no, or `a` then Enter to allow every later call of that tool from
//! the same caller for the rest of the session. Enter takes no. Tools named
//! in the `allow` config run without asking:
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
use serde::{Deserialize, Serialize};

/// The tools the user allowed for the rest of the session, each with the
/// hook that called it, in this hook's own state, which no other hook can
/// read or change. An "always" given to the driver's calls does not cover
/// the same tool called by another hook.
const ALWAYS: State<BTreeSet<Always>> = State::new("always-by-origin");

/// One "always" answer: the tool, and the hook that called it (`None` for
/// the driver).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Always {
    tool: String,
    origin: Option<String>,
}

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
        let always = Always {
            tool: call.name.clone(),
            origin: request.origin.clone(),
        };
        if self.allow.contains(&call.name) || ALWAYS.get()?.is_some_and(|allowed| allowed.contains(&always)) {
            return Ok(Decision::Allow(call));
        }
        let answer = prompt::ask(approval_question(&call, request.origin)).await?;
        match answer.as_str() {
            "y" => Ok(Decision::Allow(call)),
            "a" => {
                ALWAYS.update(|allowed| {
                    allowed.insert(always);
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
        .choice("a", format!("always, every {} call this session", view.name()))
        .confirm_choice("a")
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
        assert_eq!(question.choices[2].label, "always, every read_file call this session");
        assert!(question.needs_confirm("a"));
        assert!(!question.needs_confirm("y"));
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
    fn always_is_keyed_on_the_tool_and_its_caller() {
        let always = |tool: &str, origin: Option<&str>| Always {
            tool: tool.to_string(),
            origin: origin.map(str::to_string),
        };
        let allowed = BTreeSet::from([always("shell", None)]);
        assert!(allowed.contains(&always("shell", None)));
        assert!(!allowed.contains(&always("shell", Some("skills"))));
        assert!(!allowed.contains(&always("write_file", None)));
        let stored = serde_json::to_string(&allowed).expect("state encodes");
        assert_eq!(stored, r#"[{"tool":"shell","origin":null}]"#);
        assert_eq!(
            serde_json::from_str::<BTreeSet<Always>>(&stored).expect("state decodes"),
            allowed
        );
    }

    #[test]
    fn the_always_label_escapes_the_tool_name() {
        let call = ToolCall::new("1", "sh\u{1b}[2J", "{}");
        let question = approval_question(&call, None);
        assert_eq!(question.choices[2].label, "always, every sh\\e[2J call this session");
    }

    #[test]
    fn tool_without_arguments_shows_the_name_alone() {
        let call = ToolCall::new("1", "list_models", "{}");
        assert_eq!(approval_question(&call, None).text, "Allow list_models?");
    }
}
