//! `aw:host/conversation`: the session's one shared record of what was said,
//! which every hook reads and only the driver and granted hooks write.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use aw_data::session::{self, CONVERSATION_FILE};

use crate::bindings::conversation::{self, Error};
use crate::bindings::types::{Blob, Custom, Message, Part, ResultPart, Role};
use crate::error::{Denial, DeniedCapability, EngineError};
use crate::sandbox::HookCtx;
use crate::session::SessionEvent;

/// The conversation: in memory for reads, written whole to
/// `<session>/conversation.json` on every change, through a temporary file,
/// so a reader never sees half a write.
pub(crate) struct ConversationStore {
    file: PathBuf,
    messages: Mutex<Vec<Message>>,
}

impl ConversationStore {
    /// The conversation of the session in `session_dir`, starting with
    /// `messages`, which are written at once when there are any.
    pub(crate) fn new(session_dir: PathBuf, messages: Vec<Message>) -> Result<Self, EngineError> {
        let file = session_dir.join(CONVERSATION_FILE);
        if !messages.is_empty() {
            persist(&file, &messages).map_err(|source| EngineError::Write {
                path: file.clone(),
                source,
            })?;
        }
        Ok(Self {
            file,
            messages: Mutex::new(messages),
        })
    }

    /// The messages as they are now.
    pub(crate) fn snapshot(&self) -> Vec<Message> {
        self.messages().clone()
    }

    fn messages(&self) -> MutexGuard<'_, Vec<Message>> {
        self.messages.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn tail(&self, count: usize) -> Vec<Message> {
        let messages = self.messages();
        messages[messages.len().saturating_sub(count)..].to_vec()
    }

    /// Changes the messages with `change` and persists them; on failure the
    /// messages stay as they were.
    fn write(&self, change: impl FnOnce(&mut Vec<Message>)) -> Result<(), Error> {
        let mut messages = self.messages();
        let mut changed = messages.clone();
        change(&mut changed);
        persist(&self.file, &changed).map_err(|error| Error::Storage(error.to_string()))?;
        *messages = changed;
        Ok(())
    }
}

/// Writes `messages` to `file` whole, through a temporary file.
fn persist(file: &Path, messages: &[Message]) -> std::io::Result<()> {
    let conversation = session::Conversation::new(messages.iter().map(to_data).collect());
    aw_data::write_atomic(file, &conversation.to_json())
}

impl HookCtx {
    /// Fails, and tells the frontend, unless this hook may write the
    /// conversation.
    fn check_writer(&self) -> Result<(), Error> {
        if self.writes_conversation {
            return Ok(());
        }
        let denial = Denial {
            hook: self.hook.clone(),
            capability: DeniedCapability::ConversationWrite,
        };
        let message = denial.to_string();
        let _ = self.services.events.send(SessionEvent::Denied(denial));
        Err(Error::Denied(message))
    }
}

impl conversation::Host for HookCtx {
    fn messages(&mut self) -> Vec<Message> {
        self.services.conversation.snapshot()
    }

    fn length(&mut self) -> u32 {
        u32::try_from(self.services.conversation.messages().len()).unwrap_or(u32::MAX)
    }

    fn tail(&mut self, count: u32) -> Vec<Message> {
        self.services
            .conversation
            .tail(usize::try_from(count).unwrap_or(usize::MAX))
    }

    fn append(&mut self, message: Message) -> Result<(), Error> {
        self.check_writer()?;
        self.services.conversation.write(|messages| messages.push(message))
    }

    fn replace(&mut self, messages: Vec<Message>) -> Result<(), Error> {
        self.check_writer()?;
        self.services.conversation.write(|current| *current = messages)
    }
}

/// `message` in the conversation file's format.
fn to_data(message: &Message) -> session::Message {
    session::Message {
        role: match message.role {
            Role::User => session::Role::User,
            Role::Assistant => session::Role::Assistant,
            Role::Tool => session::Role::Tool,
        },
        parts: message.parts.iter().map(part_to_data).collect(),
    }
}

fn part_to_data(part: &Part) -> session::Part {
    match part {
        Part::Text(text) => session::Part::Text { text: text.clone() },
        Part::ToolCall(call) => session::Part::ToolCall(session::ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        }),
        Part::ToolResult(result) => session::Part::ToolResult(session::ToolResult {
            call_id: result.call_id.clone(),
            content: result.content.iter().map(result_part_to_data).collect(),
            is_error: result.is_error,
            status: result.status.clone(),
            ext: result.ext.clone(),
        }),
        Part::Blob(blob) => session::Part::Blob(blob_to_data(blob)),
        Part::Thinking(thinking) => session::Part::Thinking(session::Thinking {
            text: thinking.text.clone(),
            signature: thinking.signature.clone(),
        }),
        Part::RedactedThinking(data) => session::Part::RedactedThinking { data: data.clone() },
        Part::Custom(custom) => session::Part::Custom(custom_to_data(custom)),
    }
}

fn result_part_to_data(part: &ResultPart) -> session::ResultPart {
    match part {
        ResultPart::Text(text) => session::ResultPart::Text { text: text.clone() },
        ResultPart::Blob(blob) => session::ResultPart::Blob(blob_to_data(blob)),
        ResultPart::Custom(custom) => session::ResultPart::Custom(custom_to_data(custom)),
    }
}

fn blob_to_data(blob: &Blob) -> session::Blob {
    session::Blob {
        mime: blob.mime.clone(),
        data: blob.data.clone(),
    }
}

fn custom_to_data(custom: &Custom) -> session::Custom {
    session::Custom {
        kind: custom.type_.clone(),
        data: custom.data.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            parts: vec![Part::Text(text.into())],
        }
    }

    fn on_disk(store: &ConversationStore) -> Vec<String> {
        let file = session::Conversation::parse(&std::fs::read(&store.file).unwrap()).unwrap();
        file.messages
            .iter()
            .map(|message| match &message.parts[0] {
                session::Part::Text { text } => text.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn appends_after_a_replace_follow_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path().to_path_buf(), Vec::new()).unwrap();
        for n in ["one", "two", "three"] {
            store.write(|messages| messages.push(text(Role::User, n))).unwrap();
        }
        store
            .write(|messages| *messages = vec![text(Role::User, "summary")])
            .unwrap();
        store.write(|messages| messages.push(text(Role::User, "four"))).unwrap();
        store
            .write(|messages| messages.push(text(Role::Assistant, "five")))
            .unwrap();
        assert_eq!(on_disk(&store), ["summary", "four", "five"]);
        assert_eq!(store.tail(2), [text(Role::User, "four"), text(Role::Assistant, "five")]);
        assert_eq!(store.tail(9).len(), 3);
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("blocker"), "").unwrap();
        let store = ConversationStore::new(dir.path().join("blocker"), Vec::new()).unwrap();
        let error = store.write(|messages| messages.push(text(Role::User, "x")));
        assert!(matches!(error, Err(Error::Storage(_))));
        assert!(store.messages().is_empty());
    }
}
