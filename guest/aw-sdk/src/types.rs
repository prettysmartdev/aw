//! The values hooks exchange, from `aw:hooks/types`, with constructors and
//! accessors.

use serde::de::DeserializeOwned;

pub use crate::bindings::aw::hooks::types::{
    Blob, CallOutcome, Choice, Decision, LifecycleEvent, Message, ModelEvent, Part, Question, Rendered, Request, Role,
    StopReason, Thinking, ToolActivity, ToolCall, ToolRefusal, ToolResult, ToolRun, ToolSpec, Usage,
};
use crate::{Error, Result};

impl Message {
    /// A user message with one text part.
    ///
    /// ```
    /// let message = aw::Message::user("hello");
    /// assert_eq!(message.text(), "hello");
    /// ```
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![Part::Text(text.into())],
        }
    }

    /// A message holding the results of tool calls.
    pub fn tool_results(results: impl IntoIterator<Item = ToolResult>) -> Self {
        Self {
            role: Role::Tool,
            parts: results.into_iter().map(Part::ToolResult).collect(),
        }
    }

    /// The message's text parts, joined.
    pub fn text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The tool calls in the message.
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.parts.iter().filter_map(|part| match part {
            Part::ToolCall(call) => Some(call),
            _ => None,
        })
    }

    /// Whether the message has no content worth keeping.
    pub fn is_empty(&self) -> bool {
        self.parts.iter().all(|part| match part {
            Part::Text(text) => text.is_empty(),
            Part::Thinking(thinking) => thinking.text.is_empty() && thinking.signature.is_none(),
            _ => false,
        })
    }
}

impl Request {
    /// A request for `messages` with no system prompt, tools or parameters.
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            system: Vec::new(),
            messages,
            tools: Vec::new(),
            params: Vec::new(),
        }
    }

    /// The value of the model parameter `name`, such as `max-tokens`.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Whether the request offers a tool named `name`.
    pub fn offers(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool.name == name)
    }
}

#[expect(clippy::derivable_impls, reason = "the type is generated, so it cannot derive")]
impl Default for Usage {
    fn default() -> Self {
        Self {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: None,
            cache_write_tokens: None,
            model: None,
            cost_usd: None,
        }
    }
}

impl ToolCall {
    /// The arguments, decoded.
    ///
    /// ```
    /// #[derive(serde::Deserialize)]
    /// struct Args { path: String }
    ///
    /// let call = aw::ToolCall { id: "1".into(), name: "read_file".into(), arguments: r#"{"path":"a.txt"}"#.into() };
    /// assert_eq!(call.args::<Args>().unwrap().path, "a.txt");
    /// ```
    pub fn args<T: DeserializeOwned>(&self) -> Result<T> {
        let arguments = if self.arguments.trim().is_empty() {
            "{}"
        } else {
            &self.arguments
        };
        serde_json::from_str(arguments)
            .map_err(|error| Error::InvalidInput(format!("arguments of `{}`: {error}", self.name)))
    }

    /// A short, one-line description of what the call acts on, for display:
    /// its first string argument, such as a path or a command.
    ///
    /// ```
    /// let call = aw::ToolCall { id: "1".into(), name: "read_file".into(), arguments: r#"{"path":"src/main.rs"}"#.into() };
    /// assert_eq!(call.summary().as_deref(), Some("src/main.rs"));
    /// ```
    pub fn summary(&self) -> Option<String> {
        let arguments: serde_json::Value = serde_json::from_str(&self.arguments).ok()?;
        let first = arguments.as_object()?.values().find_map(serde_json::Value::as_str)?;
        let line = first.lines().next().unwrap_or_default().trim();
        (!line.is_empty()).then(|| line.to_string())
    }
}

impl ToolResult {
    /// A successful result of the call `call_id`.
    pub fn ok(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            content: content.into(),
            is_error: false,
            status: None,
        }
    }

    /// A failed result of the call `call_id`, which the model sees and can
    /// recover from.
    pub fn error(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            content: content.into(),
            is_error: true,
            status: None,
        }
    }

    /// The result with `status`: how the call ended, in a few words the
    /// output shows beside the call, such as `exit 101`. Models never see it.
    ///
    /// ```
    /// let result = aw::ToolResult::error("1", "tests failed").with_status("exit 101");
    /// assert_eq!(result.status.as_deref(), Some("exit 101"));
    /// ```
    pub fn with_status(mut self, status: impl Into<String>) -> Self {
        self.status = Some(status.into());
        self
    }
}

impl ToolSpec {
    /// A tool whose arguments are described by `T`'s JSON Schema.
    ///
    /// ```
    /// #[derive(schemars::JsonSchema)]
    /// struct Args {
    ///     /// The file to read.
    ///     path: String,
    /// }
    ///
    /// let spec = aw::ToolSpec::new::<Args>("read_file", "Reads a file.");
    /// assert!(spec.input_schema.contains("The file to read."));
    /// ```
    pub fn new<T: schemars::JsonSchema>(name: impl Into<String>, description: impl Into<String>) -> Self {
        let mut schema = schemars::schema_for!(T);
        schema.remove("$schema");
        schema.remove("title");
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: schema.as_value().to_string(),
        }
    }

    /// A tool that takes no arguments.
    pub fn without_args(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: r#"{"type":"object","properties":{}}"#.to_string(),
        }
    }
}

impl Question {
    /// A question with no choices yet.
    ///
    /// ```
    /// let question = aw::Question::new("Allow write_file?")
    ///     .choice("y", "yes")
    ///     .choice("n", "no")
    ///     .default_choice("n");
    /// assert_eq!(question.choices.len(), 2);
    /// ```
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            choices: Vec::new(),
            default_key: None,
        }
    }

    /// Adds a choice the user picks by pressing `key`.
    pub fn choice(mut self, key: impl Into<String>, label: impl Into<String>) -> Self {
        self.choices.push(Choice {
            key: key.into(),
            label: label.into(),
        });
        self
    }

    /// Makes `key` the answer when the user just presses Enter.
    pub fn default_choice(mut self, key: impl Into<String>) -> Self {
        self.default_key = Some(key.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_take_the_first_line_of_the_first_string() {
        let call = |arguments: &str| ToolCall {
            id: "1".into(),
            name: "t".into(),
            arguments: arguments.into(),
        };
        assert_eq!(
            call(r#"{"n":3,"command":"cargo test\nmore"}"#).summary().as_deref(),
            Some("cargo test")
        );
        assert_eq!(call("{}").summary(), None);
        assert_eq!(call("not json").summary(), None);
    }

    #[test]
    fn empty_arguments_decode_as_an_empty_object() {
        #[derive(serde::Deserialize)]
        struct None {}
        let call = ToolCall {
            id: "1".into(),
            name: "t".into(),
            arguments: String::new(),
        };
        assert!(call.args::<None>().is_ok());
        let bad = ToolCall {
            arguments: "[1]".into(),
            ..call
        };
        assert!(
            matches!(bad.args::<None>(), Err(Error::InvalidInput(message)) if message.starts_with("arguments of `t`"))
        );
    }

    #[test]
    fn tool_schemas_drop_the_meta_keys() {
        #[derive(schemars::JsonSchema)]
        #[allow(dead_code)]
        struct Args {
            /// Where.
            path: String,
        }
        let spec = ToolSpec::new::<Args>("t", "d");
        let schema: serde_json::Value = serde_json::from_str(&spec.input_schema).unwrap();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["path"]["description"], "Where.");
        assert!(schema.get("$schema").is_none() && schema.get("title").is_none());
    }

    #[test]
    fn empty_messages() {
        assert!(
            Message {
                role: Role::Assistant,
                parts: vec![Part::Text(String::new())]
            }
            .is_empty()
        );
        assert!(!Message::user("x").is_empty());
    }
}
