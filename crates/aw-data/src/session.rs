//! The session store on disk: each hook's `aw:host/state` values and the
//! conversation, under `state/sessions/<id>/`.
//!
//! ```text
//! sessions/<id>/
//! ├── conversation.json      the conversation, see `Conversation`
//! └── hooks/<hook>/<key>     one file per state key, the bytes as written
//! ```
//!
//! Hook names and keys become file names through [`path_segment`], so a
//! name that holds `:` or differs from another only in case is safe on every
//! file system.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The conversation's file in a session directory.
pub const CONVERSATION_FILE: &str = "conversation.json";

/// The version of the conversation format this build writes and reads.
pub const CONVERSATION_VERSION: u32 = 1;

/// The directory of `hook`'s state in `session_dir`.
pub fn hook_state_dir(session_dir: &Path, hook: &str) -> PathBuf {
    session_dir.join("hooks").join(path_segment(hook))
}

/// The file of state `key` in a hook's state directory.
pub fn state_file(hook_dir: &Path, key: &str) -> PathBuf {
    hook_dir.join(path_segment(key))
}

/// `name` as one file name that every common file system keeps apart from
/// any other name: bytes other than `a-z 0-9 . _ -` become `%XX`, as does a
/// leading `.` and the first letter of a Windows device name such as `con`.
pub fn path_segment(name: &str) -> String {
    let stem = name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let device = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit());
    let mut out = String::with_capacity(name.len());
    for (index, byte) in name.bytes().enumerate() {
        let plain = matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-') || (byte == b'.' && index > 0);
        if plain && !(device && index == 0) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The conversation file: `{"version": 1, "messages": [...]}`. Field and
/// case names are those of `aw:hooks/types`; `docs/wit.md` documents the
/// schema for readers in other languages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    /// The format version, [`CONVERSATION_VERSION`].
    pub version: u32,
    /// Every message, oldest first.
    pub messages: Vec<Message>,
}

/// The conversation file could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConversationError {
    /// It is not the JSON this format defines.
    #[error("the conversation is not valid: {0}")]
    Invalid(String),
    /// A later aw wrote it.
    #[error("the conversation has format version {0}, which this aw does not read")]
    UnknownVersion(u32),
}

impl Conversation {
    /// A conversation of `messages` in the current format.
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            version: CONVERSATION_VERSION,
            messages,
        }
    }

    /// The file's bytes.
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Reads a conversation file.
    pub fn parse(bytes: &[u8]) -> Result<Self, ConversationError> {
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        let Version { version } =
            serde_json::from_slice(bytes).map_err(|error| ConversationError::Invalid(error.to_string()))?;
        if version != CONVERSATION_VERSION {
            return Err(ConversationError::UnknownVersion(version));
        }
        serde_json::from_slice(bytes).map_err(|error| ConversationError::Invalid(error.to_string()))
    }
}

/// Extensions: namespaced keys with JSON values, as `[key, value]` pairs.
pub type Ext = Vec<(String, String)>;

/// Who a message is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// The user.
    User,
    /// The model.
    Assistant,
    /// Tool results.
    Tool,
}

/// One message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Who it is from.
    pub role: Role,
    /// Its parts, in order.
    pub parts: Vec<Part>,
}

/// One part of a message, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Part {
    /// Text.
    Text {
        /// The text.
        text: String,
    },
    /// A tool call the model asked for.
    ToolCall(ToolCall),
    /// The outcome of a tool call.
    ToolResult(ToolResult),
    /// Binary content.
    Blob(Blob),
    /// The model's reasoning.
    Thinking(Thinking),
    /// Reasoning the provider encrypted.
    RedactedThinking {
        /// The provider's data, as it sent it.
        data: String,
    },
    /// Data of a kind with no case of its own.
    Custom(Custom),
}

/// One piece of a tool result, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ResultPart {
    /// Text.
    Text {
        /// The text.
        text: String,
    },
    /// Binary content.
    Blob(Blob),
    /// Data of a kind with no case of its own.
    Custom(Custom),
}

/// Data named by a namespaced type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Custom {
    /// What the data is, such as `openai.audio`. Named `custom-type` in the
    /// file, since `type` tags the part.
    #[serde(rename = "custom-type")]
    pub kind: String,
    /// The data, as JSON text.
    pub data: String,
}

/// A tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The call's id.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The arguments, as the model wrote them: a JSON object in a string.
    pub arguments: String,
}

/// The outcome of a tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ToolResult {
    /// The id of the call.
    pub call_id: String,
    /// What the model is told.
    pub content: Vec<ResultPart>,
    /// Whether the call failed.
    pub is_error: bool,
    /// How it ended, for the user.
    pub status: Option<String>,
    /// Extensions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ext: Ext,
}

impl ToolResult {
    /// The text parts of the content, one per line.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                ResultPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Binary content; `data` is base64 in the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Blob {
    /// The media type.
    pub mime: String,
    /// The bytes.
    #[serde(with = "base64_bytes")]
    pub data: Vec<u8>,
}

/// The model's reasoning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thinking {
    /// The reasoning text.
    pub text: String,
    /// The provider's signature over it.
    pub signature: Option<String>,
}

/// Bytes as standard base64 with padding.
mod base64_bytes {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_distinct_safe_file_names() {
        assert_eq!(path_segment("gate-ask.always"), "gate-ask.always");
        assert_eq!(path_segment("plugin:gate"), "plugin%3Agate");
        assert_eq!(path_segment("Trace"), "%54race");
        assert_ne!(path_segment("Trace"), path_segment("trace"));
        assert_eq!(path_segment(".hidden"), "%2Ehidden");
        assert_eq!(path_segment("con"), "%63on");
        assert_eq!(path_segment("com1.txt"), "%63om1.txt");
        assert_eq!(path_segment("console"), "console");
        assert_eq!(path_segment("%3A"), "%253%41");
        let dir = hook_state_dir(Path::new("/s"), "p:h");
        assert_eq!(state_file(&dir, "k"), Path::new("/s/hooks/p%3Ah/k"));
    }

    #[test]
    fn the_conversation_round_trips_as_documented() {
        let conversation = Conversation::new(vec![
            Message {
                role: Role::User,
                parts: vec![
                    Part::Text { text: "hi".into() },
                    Part::Blob(Blob {
                        mime: "image/png".into(),
                        data: vec![1, 2, 3],
                    }),
                    Part::RedactedThinking { data: "x".into() },
                    Part::Custom(Custom {
                        kind: "a.b".into(),
                        data: "1".into(),
                    }),
                ],
            },
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult(ToolResult {
                    call_id: "c1".into(),
                    content: vec![ResultPart::Text { text: "ok".into() }],
                    is_error: false,
                    status: None,
                    ext: vec![("mcp.meta".into(), "{}".into())],
                })],
            },
        ]);
        let json: serde_json::Value = serde_json::from_slice(&conversation.to_json()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "version": 1,
                "messages": [
                    {"role": "user", "parts": [
                        {"type": "text", "text": "hi"},
                        {"type": "blob", "mime": "image/png", "data": "AQID"},
                        {"type": "redacted-thinking", "data": "x"},
                        {"type": "custom", "custom-type": "a.b", "data": "1"}
                    ]},
                    {"role": "tool", "parts": [
                        {"type": "tool-result", "call-id": "c1", "content": [{"type": "text", "text": "ok"}],
                         "is-error": false, "status": null, "ext": [["mcp.meta", "{}"]]}
                    ]}
                ]
            })
        );
        assert_eq!(Conversation::parse(&conversation.to_json()), Ok(conversation));
    }

    #[test]
    fn other_versions_are_refused() {
        assert_eq!(
            Conversation::parse(br#"{"version": 2, "messages": []}"#),
            Err(ConversationError::UnknownVersion(2))
        );
        assert!(matches!(Conversation::parse(b"[]"), Err(ConversationError::Invalid(_))));
    }
}
