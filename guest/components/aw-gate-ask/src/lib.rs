//! The default gate: asks the user before each tool call, with one keypress:
//! yes or no, or `a` then Enter to allow every later call of that tool from
//! the same caller for the rest of the session. Enter takes no. An "always"
//! holds for the tool as it was offered when the user answered: when its
//! description or input schema changes (an MCP server changes the tool, or
//! another hook starts answering the name with a different spec) the gate
//! asks again. Tools named in the `allow` config run without asking:
//!
//! ```toml
//! [[hook]]
//! name = "gate"
//! kind = "gate"
//! path = "components/aw_gate_ask.wasm"
//! config = { allow = ["read_file", "list_dir"] }
//! ```
//!
//! `mode`, also the flag `--approval`, says what happens to a call that
//! `allow` does not name: `ask` (the default) asks, `allowlist` denies it and
//! `allow-all` runs it. Only `ask` reads or writes the "always" answers. The
//! mode is fixed when the hook starts: a hook granted `terminal` can run
//! slash commands, so a mode that changed at run time could turn approvals
//! off without the question a manifest change gets.

use std::cell::Cell;
use std::collections::BTreeSet;

use aw::display::{CallView, Limits};
use aw::prelude::*;
use aw::{State, prompt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The tools the user allowed for the rest of the session, in this hook's
/// own state, which no other hook can read or change. Each entry names the
/// tool, the hook that called it and the spec the tool was offered with, so
/// an "always" given to the driver's calls does not cover the same tool
/// called by another hook, or a tool of the same name that has since changed.
/// An entry this version cannot read (one stored before the spec was part of
/// it, for one) allows nothing and is dropped at the next "always".
const ALWAYS: State<Stored> = State::new("always-by-origin");

/// One "always" answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Always {
    tool: String,
    /// The hook that called the tool; `None` for the driver.
    origin: Option<String>,
    /// [`spec_digest`] of the spec the call came with. A call without a spec
    /// has a digest of its own, so it matches only other calls without one.
    spec: String,
}

impl Always {
    fn of(request: &CheckRequest) -> Self {
        Self {
            tool: request.call.name.clone(),
            origin: request.origin.clone(),
            spec: spec_digest(request.spec.as_ref()),
        }
    }
}

/// The stored "always" answers. Reading keeps the entries that are
/// [`Always`] answers and ignores the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Entry>", into = "Vec<Always>")]
struct Stored(Vec<Always>);

/// One stored entry as read: an "always" answer, or anything else.
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Always(Always),
    Unreadable(serde::de::IgnoredAny),
}

impl From<Vec<Entry>> for Stored {
    fn from(entries: Vec<Entry>) -> Self {
        Self(
            entries
                .into_iter()
                .filter_map(|entry| match entry {
                    Entry::Always(always) => Some(always),
                    Entry::Unreadable(_) => None,
                })
                .collect(),
        )
    }
}

impl From<Stored> for Vec<Always> {
    fn from(stored: Stored) -> Self {
        stored.0
    }
}

impl Stored {
    /// Whether the answers cover `always`.
    fn covers(&self, always: &Always) -> bool {
        self.0.contains(always)
    }

    /// Adds `always`, once.
    fn remember(&mut self, always: Always) {
        if !self.covers(&always) {
            self.0.push(always);
        }
    }
}

/// The lowercase hex SHA-256 of a spec: the byte 1, then the description and
/// the input schema, each preceded by its length in bytes as a little-endian
/// `u64`, so that no two specs share an encoding. No spec is the byte 0
/// alone. The name is not hashed: it is the entry's `tool`.
fn spec_digest(spec: Option<&ToolSpec>) -> String {
    let mut hasher = Sha256::new();
    match spec {
        None => hasher.update([0]),
        Some(spec) => {
            hasher.update([1]);
            for field in [&spec.description, &spec.input_schema] {
                hasher.update(u64::try_from(field.len()).unwrap_or(u64::MAX).to_le_bytes());
                hasher.update(field.as_bytes());
            }
        }
    }
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why `allowlist` denies a call, as the user and the model see it.
const NOT_ALLOWED: &str = "only tools in the gate's allow list run (approval mode allowlist)";

/// What the gate logs once in `allow-all`.
const APPROVALS_OFF: &str = "approvals are off (approval mode allow-all): tool calls run without asking";

/// The gate's config. `mode` is a setting: `--approval` sets it for a run.
#[derive(Deserialize, aw::Config, aw::Settings)]
#[serde(deny_unknown_fields)]
struct Ask {
    /// Tools that run without asking.
    #[serde(default)]
    allow: BTreeSet<String>,
    /// How tool calls are approved: `ask` asks about each call `allow` does
    /// not name, `allowlist` denies it, `allow-all` runs every call.
    #[serde(default)]
    #[config(one_of = ["ask", "allowlist", "allow-all"], default = "ask")]
    #[setting(
        doc = "How tool calls are approved",
        flag = "approval",
        one_of = ["ask", "allowlist", "allow-all"],
        default = "ask"
    )]
    mode: Mode,
    /// Whether this instance has logged [`APPROVALS_OFF`].
    #[serde(skip)]
    warned: Cell<bool>,
}

/// How calls are approved.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Mode {
    #[default]
    Ask,
    Allowlist,
    AllowAll,
}

#[aw::hook]
impl Gate for Ask {
    async fn check(&self, request: CheckRequest) -> aw::Result<Decision> {
        if self.mode == Mode::AllowAll && !self.warned.replace(true) {
            aw::log!(warn, "{APPROVALS_OFF}");
        }
        if self.mode == Mode::AllowAll || self.allow.contains(&request.call.name) {
            return Ok(Decision::Allow(request.call));
        }
        if self.mode == Mode::Allowlist {
            return Ok(Decision::Deny(NOT_ALLOWED.to_string()));
        }
        let always = Always::of(&request);
        let call = request.call;
        if ALWAYS.get()?.is_some_and(|stored| stored.covers(&always)) {
            return Ok(Decision::Allow(call));
        }
        let answer = prompt::ask(approval_question(&call, request.origin)).await?;
        match answer.as_str() {
            "y" => Ok(Decision::Allow(call)),
            "a" => {
                ALWAYS.update(|stored| stored.remember(always))?;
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

    fn spec(description: &str, schema: &str) -> ToolSpec {
        let mut spec = ToolSpec::new::<serde_json::Value>("shell", description);
        spec.input_schema = schema.to_string();
        spec
    }

    fn request(tool: &str, origin: Option<&str>, spec: Option<ToolSpec>) -> CheckRequest {
        let mut request = CheckRequest::new(ToolCall::new("1", tool, "{}"));
        request.origin = origin.map(str::to_string);
        request.spec = spec;
        request
    }

    fn always(tool: &str, origin: Option<&str>, spec: Option<ToolSpec>) -> Always {
        Always::of(&request(tool, origin, spec))
    }

    #[test]
    fn always_is_keyed_on_the_tool_its_caller_and_its_spec() {
        let offered = spec("Runs a command.", r#"{"type":"object"}"#);
        let mut stored = Stored::default();
        stored.remember(always("shell", None, Some(offered.clone())));
        assert!(stored.covers(&always("shell", None, Some(offered.clone()))));
        assert!(!stored.covers(&always("shell", Some("skills"), Some(offered.clone()))));
        assert!(!stored.covers(&always("write_file", None, Some(offered.clone()))));
        // A changed description or schema, or no spec at all, asks again.
        let described = spec("Runs a command as root.", r#"{"type":"object"}"#);
        assert!(!stored.covers(&always("shell", None, Some(described))));
        let reshaped = spec("Runs a command.", r#"{"type":"object","properties":{}}"#);
        assert!(!stored.covers(&always("shell", None, Some(reshaped))));
        assert!(!stored.covers(&always("shell", None, None)));
    }

    #[test]
    fn an_always_without_a_spec_covers_only_calls_without_one() {
        let mut stored = Stored::default();
        stored.remember(always("shell", None, None));
        assert!(stored.covers(&always("shell", None, None)));
        assert!(!stored.covers(&always("shell", None, Some(spec("", "")))));
        assert!(!stored.covers(&always("shell", Some("skills"), None)));
    }

    #[test]
    fn the_spec_digest_is_stable_and_separates_its_fields() {
        assert_eq!(
            spec_digest(Some(&spec("Fixture tool state_get.", r#"{"type":"object"}"#))),
            "85b4d9bb1b8e3eb60f6da2287857c378601fdca95bf957216bcd99532a2951f0"
        );
        assert_eq!(
            spec_digest(None),
            "6e340b9cffb37a989ca544e6bb780a2c78901d3fb33738768511a30617afa01d"
        );
        assert_ne!(spec_digest(None), spec_digest(Some(&spec("", ""))));
        assert_ne!(spec_digest(Some(&spec("ab", "c"))), spec_digest(Some(&spec("a", "bc"))));
        // The name and extensions are not part of it.
        let mut renamed = spec("ab", "c");
        renamed.name = "other".to_string();
        renamed.ext.push(("mcp.annotations".to_string(), "{}".to_string()));
        let renamed = renamed.with_effect(aw::Effect::Pure);
        assert_eq!(spec_digest(Some(&renamed)), spec_digest(Some(&spec("ab", "c"))));
    }

    #[test]
    fn the_stored_form_names_the_tool_the_caller_and_the_spec_digest() {
        let mut stored = Stored::default();
        stored.remember(always("shell", None, None));
        stored.remember(always("shell", Some("skills"), Some(spec("d", "{}"))));
        // The same answer again is stored once.
        stored.remember(always("shell", None, None));
        assert_eq!(stored.0.len(), 2);
        let text = serde_json::to_string(&stored).expect("state encodes");
        let digest = spec_digest(Some(&spec("d", "{}")));
        let none = spec_digest(None);
        assert_eq!(
            text,
            format!(
                r#"[{{"tool":"shell","origin":null,"spec":"{none}"}},{{"tool":"shell","origin":"skills","spec":"{digest}"}}]"#
            )
        );
        assert_eq!(serde_json::from_str::<Stored>(&text).expect("state decodes"), stored);
    }

    #[test]
    fn entries_that_cannot_be_read_are_ignored_and_dropped() {
        // An entry from before the spec was part of it, entries of the wrong
        // shape, and one with a field this version does not know.
        let none = spec_digest(None);
        let text = format!(
            r#"[
            {{"tool":"shell","origin":null}},
            "shell",
            7,
            null,
            {{"tool":"shell","origin":null,"spec":null}},
            {{"tool":"shell","origin":null,"spec":3}},
            {{"tool":"shell","origin":null,"spec":"{none}","extra":true}},
            {{"tool":"list_dir","origin":null,"spec":"{none}"}}
        ]"#
        );
        let mut stored: Stored = serde_json::from_str(&text).expect("unreadable entries are not a failure");
        assert_eq!(stored.0.len(), 1);
        assert!(!stored.covers(&always("shell", None, None)));
        assert!(!stored.covers(&always("shell", None, Some(spec("", "")))));
        assert!(stored.covers(&always("list_dir", None, None)));
        stored.remember(always("shell", None, None));
        assert_eq!(
            serde_json::to_string(&stored).expect("state encodes"),
            format!(
                r#"[{{"tool":"list_dir","origin":null,"spec":"{none}"}},{{"tool":"shell","origin":null,"spec":"{none}"}}]"#
            )
        );
    }

    #[test]
    fn a_stored_value_that_is_not_a_list_is_an_error_not_an_allow() {
        assert!(serde_json::from_str::<Stored>(r#"{"tool":"shell"}"#).is_err());
        assert!(serde_json::from_str::<Stored>("not json").is_err());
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
