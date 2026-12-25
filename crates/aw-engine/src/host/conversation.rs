//! `aw:host/conversation`: the session's one shared record of what was said,
//! which every hook reads and only the driver and granted hooks write.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use aw_data::session::{self, ConversationError, ConversationLog};

use crate::bindings::conversation::{self, Error};
use crate::bindings::types::{Blob, Custom, Message, Part, ResultPart, Role, ToolCall, ToolResult};
use crate::error::{Denial, DeniedCapability, EngineError};
use crate::sandbox::HookCtx;
use crate::session::SessionEvent;

/// The conversation: in memory for reads, and on disk as the session's
/// append-only [`ConversationLog`]. One lock covers both, held across each
/// whole operation (blobs, write, sync, rename and the in-memory change), so
/// the order in memory is the order on disk and no read sees a write half
/// done.
pub(crate) struct ConversationStore {
    inner: Mutex<Inner>,
}

struct Inner {
    log: ConversationLog,
    messages: Vec<Message>,
}

impl ConversationStore {
    /// The conversation of the session in `session_dir`: what its log holds,
    /// followed by `messages`, which are appended at once.
    pub(crate) fn new(session_dir: &Path, messages: Vec<Message>) -> Result<Self, EngineError> {
        let (mut log, stored) = ConversationLog::open(session_dir).map_err(EngineError::from)?;
        let mut current: Vec<Message> = stored.iter().map(from_data).collect();
        log.append(&messages.iter().map(to_data).collect::<Vec<_>>())
            .map_err(EngineError::from)?;
        current.extend(messages);
        Ok(Self {
            inner: Mutex::new(Inner { log, messages: current }),
        })
    }

    /// The messages as they are now.
    pub(crate) fn snapshot(&self) -> Vec<Message> {
        self.lock().messages.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn length(&self) -> usize {
        self.lock().messages.len()
    }

    fn tail(&self, count: usize) -> Vec<Message> {
        let inner = self.lock();
        inner.messages[inner.messages.len().saturating_sub(count)..].to_vec()
    }

    /// Appends `message`; on failure the conversation stays as it was.
    pub(crate) fn append(&self, message: Message) -> Result<(), Error> {
        let mut inner = self.lock();
        inner.log.append(&[to_data(&message)]).map_err(storage)?;
        inner.messages.push(message);
        Ok(())
    }

    /// Replaces the messages; on failure the conversation stays as it was.
    pub(crate) fn replace(&self, messages: Vec<Message>) -> Result<(), Error> {
        let mut inner = self.lock();
        inner
            .log
            .replace(&messages.iter().map(to_data).collect::<Vec<_>>())
            .map_err(storage)?;
        inner.messages = messages;
        Ok(())
    }
}

fn storage(error: ConversationError) -> Error {
    Error::Storage(error.to_string())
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
        u32::try_from(self.services.conversation.length()).unwrap_or(u32::MAX)
    }

    fn tail(&mut self, count: u32) -> Vec<Message> {
        self.services
            .conversation
            .tail(usize::try_from(count).unwrap_or(usize::MAX))
    }

    fn append(&mut self, message: Message) -> Result<(), Error> {
        self.check_writer()?;
        self.services.conversation.append(message)
    }

    fn replace(&mut self, messages: Vec<Message>) -> Result<(), Error> {
        self.check_writer()?;
        self.services.conversation.replace(messages)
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
    session::Blob::new(blob.mime.clone(), blob.data.clone())
}

fn custom_to_data(custom: &Custom) -> session::Custom {
    session::Custom {
        kind: custom.type_.clone(),
        data: custom.data.clone(),
    }
}

/// `message` from the conversation file's format.
fn from_data(message: &session::Message) -> Message {
    Message {
        role: match message.role {
            session::Role::User => Role::User,
            session::Role::Assistant => Role::Assistant,
            session::Role::Tool => Role::Tool,
        },
        parts: message.parts.iter().map(part_from_data).collect(),
    }
}

fn part_from_data(part: &session::Part) -> Part {
    match part {
        session::Part::Text { text } => Part::Text(text.clone()),
        session::Part::ToolCall(call) => Part::ToolCall(ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        }),
        session::Part::ToolResult(result) => Part::ToolResult(ToolResult {
            call_id: result.call_id.clone(),
            content: result.content.iter().map(result_part_from_data).collect(),
            is_error: result.is_error,
            status: result.status.clone(),
            ext: result.ext.clone(),
        }),
        session::Part::Blob(blob) => Part::Blob(blob_from_data(blob)),
        session::Part::Thinking(thinking) => Part::Thinking(crate::bindings::types::Thinking {
            text: thinking.text.clone(),
            signature: thinking.signature.clone(),
        }),
        session::Part::RedactedThinking { data } => Part::RedactedThinking(data.clone()),
        session::Part::Custom(custom) => Part::Custom(custom_from_data(custom)),
    }
}

fn result_part_from_data(part: &session::ResultPart) -> ResultPart {
    match part {
        session::ResultPart::Text { text } => ResultPart::Text(text.clone()),
        session::ResultPart::Blob(blob) => ResultPart::Blob(blob_from_data(blob)),
        session::ResultPart::Custom(custom) => ResultPart::Custom(custom_from_data(custom)),
    }
}

fn blob_from_data(blob: &session::Blob) -> Blob {
    Blob {
        mime: blob.mime.clone(),
        data: blob.data().to_vec(),
    }
}

fn custom_from_data(custom: &session::Custom) -> Custom {
    Custom {
        type_: custom.kind.clone(),
        data: custom.data.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            parts: vec![Part::Text(text.into())],
        }
    }

    fn words(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .map(|message| match &message.parts[0] {
                Part::Text(text) => text.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn on_disk(dir: &Path) -> Vec<String> {
        let messages: Vec<Message> = ConversationLog::read(dir).unwrap().iter().map(from_data).collect();
        words(&messages)
    }

    #[test]
    fn a_log_that_cannot_be_read_is_not_a_write_error() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("conversation.jsonl");
        // A directory is there, and is no file aw can read.
        std::fs::create_dir(&log).unwrap();
        match ConversationStore::new(dir.path(), Vec::new()) {
            Err(EngineError::Read { path, .. }) => assert_eq!(path, log),
            other => panic!("{:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn appends_after_a_replace_follow_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConversationStore::new(dir.path(), Vec::new()).unwrap();
        for n in ["one", "two", "three"] {
            store.append(text(Role::User, n)).unwrap();
        }
        store.replace(vec![text(Role::User, "summary")]).unwrap();
        store.append(text(Role::User, "four")).unwrap();
        store.append(text(Role::Assistant, "five")).unwrap();
        assert_eq!(on_disk(dir.path()), ["summary", "four", "five"]);
        assert_eq!(store.tail(2), [text(Role::User, "four"), text(Role::Assistant, "five")]);
        assert_eq!(store.tail(9).len(), 3);
        assert_eq!(store.length(), 3);
    }

    #[test]
    fn a_reopened_store_holds_what_was_written_and_its_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let image = Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult(ToolResult {
                call_id: "c".into(),
                content: vec![ResultPart::Blob(Blob {
                    mime: "image/png".into(),
                    data: vec![1, 2, 3],
                })],
                is_error: false,
                status: None,
                ext: Vec::new(),
            })],
        };
        let store = ConversationStore::new(dir.path(), vec![text(Role::User, "seed")]).unwrap();
        store.append(image.clone()).unwrap();
        drop(store);
        let store = ConversationStore::new(dir.path(), Vec::new()).unwrap();
        assert_eq!(store.snapshot(), [text(Role::User, "seed"), image]);
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("s");
        let store = ConversationStore::new(&session, Vec::new()).unwrap();
        std::fs::write(&session, "").unwrap();
        let error = store.append(text(Role::User, "x"));
        assert!(matches!(error, Err(Error::Storage(_))));
        let error = store.replace(vec![text(Role::User, "x")]);
        assert!(matches!(error, Err(Error::Storage(_))));
        assert_eq!(store.length(), 0);
    }

    #[test]
    fn concurrent_appends_all_land_in_the_order_they_were_granted() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ConversationStore::new(dir.path(), Vec::new()).unwrap());
        let writers: Vec<_> = (0..8)
            .map(|writer| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    for n in 0..25 {
                        store.append(text(Role::User, &format!("{writer}.{n}"))).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let memory = words(&store.snapshot());
        assert_eq!(memory.len(), 200);
        assert_eq!(on_disk(dir.path()), memory);
        for writer in 0..8 {
            let own: Vec<_> = memory
                .iter()
                .filter(|word| word.starts_with(&format!("{writer}.")))
                .collect();
            let expected: Vec<_> = (0..25).map(|n| format!("{writer}.{n}")).collect();
            assert_eq!(own, expected.iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_replace_racing_appends_loses_and_reorders_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ConversationStore::new(dir.path(), Vec::new()).unwrap());
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    for n in 0..30 {
                        store.append(text(Role::User, &format!("{writer}.{n}"))).unwrap();
                    }
                })
            })
            .collect();
        let replacer = {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                for _ in 0..5 {
                    std::thread::yield_now();
                    store.replace(vec![text(Role::User, "summary")]).unwrap();
                }
            })
        };
        for writer in writers {
            writer.join().unwrap();
        }
        replacer.join().unwrap();
        let memory = words(&store.snapshot());
        assert_eq!(on_disk(dir.path()), memory);
        assert_eq!(memory[0], "summary", "{memory:?}");
        assert!(memory[1..].iter().all(|word| word != "summary"));
        for writer in 0..4 {
            let own: Vec<usize> = memory
                .iter()
                .filter_map(|word| word.strip_prefix(&format!("{writer}.")))
                .map(|n| n.parse().unwrap())
                .collect();
            // What follows the last replace is the rest of each writer's
            // appends, in order.
            assert!(own.windows(2).all(|pair| pair[1] == pair[0] + 1), "{own:?}");
            assert!(own.is_empty() || own.last() == Some(&29), "{memory:?}");
        }
    }
}
