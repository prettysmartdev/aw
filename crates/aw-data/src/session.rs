//! The session store on disk: each hook's `aw:host/state` values and the
//! conversation, under `state/sessions/<id>/`.
//!
//! ```text
//! sessions/<id>/
//! ├── session.json           what the session runs, see `SessionRecord`
//! ├── lock                   held by the aw process using the session
//! ├── conversation.jsonl     the conversation, see `ConversationLog`
//! ├── blobs/<sha256>         the bytes of each blob part, named by their hash
//! └── hooks/<hook>/<key>     one file per state key, the bytes as written
//! ```
//!
//! Hook names and keys become file names through [`path_segment`], so a
//! name that holds `:` or differs from another only in case is safe on every
//! file system.

mod record;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Digest, FileAction};

pub use record::{
    MIN_ID_PREFIX, RECORD_FILE, RECORD_VERSION, RecordedDriver, RecordedManifest, SessionLookupError, SessionRecord,
    SessionRecordError, SessionStore, StoredSession, recorded_path, same_path,
};

/// The conversation's log in a session directory.
pub const CONVERSATION_FILE: &str = "conversation.jsonl";

/// The directory of the conversation's blobs in a session directory.
pub const BLOBS_DIR: &str = "blobs";

/// The file an aw process locks while it uses a session.
pub const LOCK_FILE: &str = "lock";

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

/// The name [`path_segment`] made `segment` from; none when it made no such
/// file name.
fn segment_name(segment: &str) -> Option<String> {
    let mut name = Vec::with_capacity(segment.len());
    let mut bytes = segment.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let digits = [bytes.next()?, bytes.next()?];
            name.push(u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?);
        } else {
            name.push(byte);
        }
    }
    let name = String::from_utf8(name).ok()?;
    (path_segment(&name) == segment).then_some(name)
}

/// Each hook's state in `session_dir`, by hook and key; empty for a session
/// without any. Files aw does not name so, such as a temporary file a crash
/// left, are passed over.
pub fn read_hook_state(session_dir: &Path) -> Result<BTreeMap<String, BTreeMap<String, Vec<u8>>>, StateReadError> {
    fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, StateReadError> {
        let io = |source| StateReadError {
            path: dir.to_path_buf(),
            source,
        };
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(error)),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io)?;
            if let Some(name) = entry.file_name().to_str().and_then(segment_name) {
                found.push((name, entry.path()));
            }
        }
        Ok(found)
    }
    let mut hooks = BTreeMap::new();
    for (hook, dir) in entries(&session_dir.join("hooks"))? {
        let mut values = BTreeMap::new();
        for (key, path) in entries(&dir)? {
            let value = std::fs::read(&path).map_err(|source| StateReadError { path, source })?;
            values.insert(key, value);
        }
        if !values.is_empty() {
            hooks.insert(hook, values);
        }
    }
    Ok(hooks)
}

/// A hook's stored state could not be read.
#[derive(Debug, thiserror::Error)]
#[error("could not read {}", path.display())]
pub struct StateReadError {
    /// The file or directory.
    pub path: PathBuf,
    /// The I/O error.
    #[source]
    pub source: io::Error,
}

/// An exclusive lock on a session, held by the one aw process that uses it
/// and released when dropped, so two processes never interleave writes to
/// its conversation or state.
#[derive(Debug)]
pub struct SessionLock {
    _file: File,
}

/// A session could not be locked.
#[derive(Debug, thiserror::Error)]
pub enum SessionLockError {
    /// Another process holds the lock.
    #[error("another aw is using the session in {}", dir.display())]
    Held {
        /// The session directory.
        dir: PathBuf,
    },
    /// The lock file could not be created or locked.
    #[error("could not lock {}", path.display())]
    Io {
        /// The lock file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
}

impl SessionLock {
    /// Locks the session in `session_dir`, creating the directory, without
    /// waiting: a lock another process holds is [`SessionLockError::Held`].
    pub fn acquire(session_dir: &Path) -> Result<Self, SessionLockError> {
        let path = session_dir.join(LOCK_FILE);
        let io = |source| SessionLockError::Io {
            path: path.clone(),
            source,
        };
        crate::fs::create_owner_dir(session_dir).map_err(io)?;
        let file = crate::fs::owner_only(&mut OpenOptions::new())
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(SessionLockError::Held {
                dir: session_dir.to_path_buf(),
            }),
            Err(std::fs::TryLockError::Error(source)) => Err(io(source)),
        }
    }
}

/// The conversation log could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum ConversationError {
    /// A file of the log could not be read or written.
    #[error("could not {action} {}", path.display())]
    Io {
        /// What aw was doing: reading or writing.
        action: FileAction,
        /// The file or directory.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: io::Error,
    },
    /// The first line is not a `{"version":1}` header.
    #[error("the conversation log {} does not start with a version header", path.display())]
    MissingHeader {
        /// The log.
        path: PathBuf,
    },
    /// A later aw wrote the log.
    #[error("the conversation log {} has format version {version}, which this aw does not read", path.display())]
    UnknownVersion {
        /// The log.
        path: PathBuf,
        /// The version in its header.
        version: u64,
    },
    /// A complete line that is not a message.
    #[error("line {line} of the conversation log {} is not a valid message: {reason}", path.display())]
    CorruptLine {
        /// The log.
        path: PathBuf,
        /// The line's number, from 1.
        line: usize,
        /// What is wrong with it.
        reason: String,
    },
    /// A message names a blob whose file is gone.
    #[error("the conversation's blob {hash} is missing from {}", path.display())]
    MissingBlob {
        /// The blob's hash.
        hash: String,
        /// Where its file should be.
        path: PathBuf,
    },
    /// A blob file's bytes do not hash to its name.
    #[error("the conversation's blob {} does not match its hash", path.display())]
    BlobMismatch {
        /// The blob's file.
        path: PathBuf,
    },
}

/// The conversation as an append-only log, `conversation.jsonl`: a
/// `{"version":1}` header line, then one [`Message`] per line, oldest
/// first. Blob bytes live in `blobs/<sha256>` and a blob part carries their
/// hash. `docs/06-wit-interfaces.md` documents the format for readers in other languages.
///
/// An append writes its lines in one write and syncs them; a replace writes
/// the whole log to `conversation.jsonl.tmp`, syncs it and renames it over
/// the log, so a reader sees the log before or after it. A last line with no
/// newline that does not parse is an append a crash cut short: loading
/// ignores it and the next append truncates it away.
///
/// The log has one owner, which serializes every operation (`&mut self`);
/// [`SessionLock`] keeps other processes out.
#[derive(Debug)]
pub struct ConversationLog {
    dir: PathBuf,
    file: PathBuf,
    blobs: PathBuf,
    /// The length of the log's valid bytes; 0 when it has no header yet.
    len: u64,
    /// The valid bytes end in a complete line with no newline.
    needs_newline: bool,
    /// The file may hold bytes past `len`: a torn or failed append.
    dirty: bool,
}

impl ConversationLog {
    /// Opens the log of the session in `session_dir` and reads its
    /// messages, with each blob's bytes; a session with no log has none.
    pub fn open(session_dir: &Path) -> Result<(Self, Vec<Message>), ConversationError> {
        let mut log = Self {
            dir: session_dir.to_path_buf(),
            file: session_dir.join(CONVERSATION_FILE),
            blobs: session_dir.join(BLOBS_DIR),
            len: 0,
            needs_newline: false,
            dirty: false,
        };
        let bytes = match std::fs::read(&log.file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((log, Vec::new())),
            Err(source) => return Err(log.io(FileAction::Read, &log.file, source)),
        };
        let mut messages = log.parse(&bytes)?;
        for message in &mut messages {
            for blob in blobs_mut(message) {
                log.resolve(blob)?;
            }
        }
        Ok((log, messages))
    }

    /// The messages of the session in `session_dir`, as [`open`](Self::open)
    /// reads them.
    pub fn read(session_dir: &Path) -> Result<Vec<Message>, ConversationError> {
        Self::open(session_dir).map(|(_, messages)| messages)
    }

    /// Reads the log's lines, setting how much of it is valid.
    fn parse(&mut self, bytes: &[u8]) -> Result<Vec<Message>, ConversationError> {
        let mut messages = Vec::new();
        let mut header = false;
        let mut start = 0;
        let mut number = 0;
        while start < bytes.len() {
            number += 1;
            let (end, next, complete) = match bytes[start..].iter().position(|&byte| byte == b'\n') {
                Some(offset) => (start + offset, start + offset + 1, true),
                None => (bytes.len(), bytes.len(), false),
            };
            let line = &bytes[start..end];
            let parsed = if header {
                serde_json::from_slice::<Message>(line).map(Some)
            } else {
                serde_json::from_slice::<serde_json::Value>(line).map(|_| None)
            };
            match parsed {
                // A torn append from a crash: ignore it.
                Err(_) if !complete => break,
                Err(error) if header => {
                    return Err(ConversationError::CorruptLine {
                        path: self.file.clone(),
                        line: number,
                        reason: error.to_string(),
                    });
                }
                Err(_) => {
                    return Err(ConversationError::MissingHeader {
                        path: self.file.clone(),
                    });
                }
                Ok(Some(message)) => messages.push(message),
                Ok(None) => {
                    self.check_header(line)?;
                    header = true;
                }
            }
            self.len = next as u64;
            self.needs_newline = !complete;
            start = next;
        }
        self.dirty = self.len < bytes.len() as u64;
        Ok(messages)
    }

    fn check_header(&self, line: &[u8]) -> Result<(), ConversationError> {
        #[derive(Deserialize)]
        struct Header {
            version: u64,
        }
        let Header { version } = serde_json::from_slice(line).map_err(|_| ConversationError::MissingHeader {
            path: self.file.clone(),
        })?;
        if version != u64::from(CONVERSATION_VERSION) {
            return Err(ConversationError::UnknownVersion {
                path: self.file.clone(),
                version,
            });
        }
        Ok(())
    }

    /// Appends `messages`: their blobs first, then their lines in one write,
    /// synced before it returns. On failure the log is as it was; the bytes
    /// of a partial write are truncated away by the next append.
    pub fn append(&mut self, messages: &[Message]) -> Result<(), ConversationError> {
        if messages.is_empty() {
            return Ok(());
        }
        self.store_blobs(messages)?;
        let mut out = Vec::new();
        if self.len == 0 {
            out.extend_from_slice(&header_line());
        } else if self.needs_newline {
            out.push(b'\n');
        }
        for message in messages {
            out.extend(self.line(message)?);
        }
        let created = self.len == 0;
        let file = self.file.clone();
        let result = (|| {
            crate::fs::create_owner_dir(&self.dir)?;
            let mut log = crate::fs::owner_only(&mut OpenOptions::new())
                .create(true)
                .truncate(false)
                .write(true)
                .open(&file)?;
            if self.dirty || created {
                log.set_len(self.len)?;
            }
            log.seek(SeekFrom::Start(self.len))?;
            self.dirty = true;
            log.write_all(&out)?;
            log.sync_all()?;
            if created {
                sync_dir(&self.dir)?;
            }
            Ok(())
        })();
        result.map_err(|source| self.io(FileAction::Write, &file, source))?;
        self.len += out.len() as u64;
        self.needs_newline = false;
        self.dirty = false;
        Ok(())
    }

    /// Replaces the log with `messages`: their blobs first, then the whole
    /// log through a temporary file of this process's own, synced and renamed
    /// over it.
    pub fn replace(&mut self, messages: &[Message]) -> Result<(), ConversationError> {
        self.store_blobs(messages)?;
        let mut out = header_line();
        for message in messages {
            out.extend(self.line(message)?);
        }
        // A name of this process's own, created new: nothing already at
        // the name, a link included, is written through.
        let temp = self.dir.join(format!("{CONVERSATION_FILE}.{}.tmp", std::process::id()));
        let result = (|| {
            crate::fs::create_owner_dir(&self.dir)?;
            let _ = std::fs::remove_file(&temp);
            let mut file = crate::fs::owner_only(&mut OpenOptions::new())
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(&out)?;
            file.sync_all()?;
            std::fs::rename(&temp, &self.file)?;
            sync_dir(&self.dir)
        })();
        if let Err(source) = result {
            let _ = std::fs::remove_file(&temp);
            return Err(self.io(FileAction::Write, &self.file, source));
        }
        self.len = out.len() as u64;
        self.needs_newline = false;
        self.dirty = false;
        Ok(())
    }

    /// `message` as one line of the log.
    fn line(&self, message: &Message) -> Result<Vec<u8>, ConversationError> {
        let mut line =
            serde_json::to_vec(message).map_err(|error| self.io(FileAction::Write, &self.file, error.into()))?;
        line.push(b'\n');
        Ok(line)
    }

    /// Writes each blob of `messages` that is not stored yet.
    fn store_blobs(&self, messages: &[Message]) -> Result<(), ConversationError> {
        let mut stored = false;
        for blob in messages.iter().flat_map(blobs) {
            let path = self.blob_path(blob.sha256);
            if path.exists() {
                continue;
            }
            crate::write_atomic_private(&path, &blob.data)
                .map_err(|source| self.io(FileAction::Write, &path, source))?;
            stored = true;
        }
        if stored {
            sync_dir(&self.blobs).map_err(|source| self.io(FileAction::Write, &self.blobs, source))?;
        }
        Ok(())
    }

    /// Reads `blob`'s bytes from its file.
    fn resolve(&self, blob: &mut Blob) -> Result<(), ConversationError> {
        let path = self.blob_path(blob.sha256);
        let data = match std::fs::read(&path) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ConversationError::MissingBlob {
                    hash: blob.sha256.to_string(),
                    path,
                });
            }
            Err(source) => return Err(self.io(FileAction::Read, &path, source)),
        };
        if Digest::of(&data) != blob.sha256 {
            return Err(ConversationError::BlobMismatch { path });
        }
        blob.data = data;
        Ok(())
    }

    fn blob_path(&self, hash: Digest) -> PathBuf {
        self.blobs.join(hash.to_string())
    }

    fn io(&self, action: FileAction, path: &Path, source: io::Error) -> ConversationError {
        ConversationError::Io {
            action,
            path: path.to_path_buf(),
            source,
        }
    }
}

/// The log's first line.
fn header_line() -> Vec<u8> {
    format!("{{\"version\":{CONVERSATION_VERSION}}}\n").into_bytes()
}

/// Makes the entries of `dir` durable where the platform allows it.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// The blobs of `message`, in its parts and its tool results.
fn blobs(message: &Message) -> impl Iterator<Item = &Blob> {
    message.parts.iter().flat_map(|part| match part {
        Part::Blob(blob) => vec![blob],
        Part::ToolResult(result) => result
            .content
            .iter()
            .filter_map(|part| match part {
                ResultPart::Blob(blob) => Some(blob),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    })
}

fn blobs_mut(message: &mut Message) -> impl Iterator<Item = &mut Blob> {
    message.parts.iter_mut().flat_map(|part| match part {
        Part::Blob(blob) => vec![blob],
        Part::ToolResult(result) => result
            .content
            .iter_mut()
            .filter_map(|part| match part {
                ResultPart::Blob(blob) => Some(blob),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    })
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

/// Binary content. In the log a blob part holds `mime` and the bytes'
/// `sha256`; the bytes are in `blobs/<sha256>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Blob {
    /// The media type.
    pub mime: String,
    /// The SHA-256 of `data`, as 64 lowercase hex digits in the log.
    #[serde(with = "hex_digest")]
    sha256: Digest,
    /// The bytes, read from the blob's file.
    #[serde(skip)]
    data: Vec<u8>,
}

impl Blob {
    /// A blob of `data`.
    pub fn new(mime: String, data: Vec<u8>) -> Self {
        Self {
            mime,
            sha256: Digest::of(&data),
            data,
        }
    }

    /// The bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The SHA-256 of the bytes, which names the blob's file.
    pub fn sha256(&self) -> Digest {
        self.sha256
    }
}

/// The model's reasoning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thinking {
    /// The reasoning text.
    pub text: String,
    /// The provider's signature over it.
    pub signature: Option<String>,
}

/// A digest as 64 lowercase hex digits.
mod hex_digest {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::Digest;

    pub(super) fn serialize<S: Serializer>(digest: &Digest, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(digest)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Digest, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.starts_with("sha256:") {
            return Err(serde::de::Error::custom("expected 64 lowercase hex digits"));
        }
        text.parse()
            .map_err(|_| serde::de::Error::custom("expected 64 lowercase hex digits"))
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
    fn hook_state_is_read_back_under_its_names() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_hook_state(dir.path()).unwrap().is_empty());
        for (hook, key) in [("gate", "always-by-origin"), ("p:Gate", "Key.a"), ("con", "k")] {
            let file = state_file(&hook_state_dir(dir.path(), hook), key);
            crate::write_atomic_private(&file, key.as_bytes()).unwrap();
        }
        std::fs::write(dir.path().join("hooks/gate/.k.1.0.tmp"), b"torn").unwrap();
        std::fs::create_dir(dir.path().join("hooks/empty")).unwrap();
        let state = read_hook_state(dir.path()).unwrap();
        assert_eq!(state.keys().collect::<Vec<_>>(), ["con", "gate", "p:Gate"]);
        assert_eq!(state["gate"].keys().collect::<Vec<_>>(), ["always-by-origin"]);
        assert_eq!(state["p:Gate"]["Key.a"], b"Key.a");
        for name in ["%", "%4", "%zz", "%61", ".x", "A"] {
            assert_eq!(segment_name(name), None, "{name}");
        }
    }

    fn text(text: &str) -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::Text { text: text.into() }],
        }
    }

    fn image(data: &[u8]) -> Message {
        Message {
            role: Role::User,
            parts: vec![Part::Blob(Blob::new("image/png".into(), data.to_vec()))],
        }
    }

    fn texts(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .map(|message| match &message.parts[0] {
                Part::Text { text } => text.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn file(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(CONVERSATION_FILE)).unwrap()
    }

    #[test]
    fn the_log_is_written_as_documented() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        let tool = Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult(ToolResult {
                call_id: "c1".into(),
                content: vec![
                    ResultPart::Text { text: "ok".into() },
                    ResultPart::Blob(Blob::new("image/png".into(), vec![9])),
                ],
                is_error: false,
                status: None,
                ext: vec![("mcp.meta".into(), "{}".into())],
            })],
        };
        let user = Message {
            role: Role::User,
            parts: vec![
                Part::Text { text: "hi".into() },
                Part::Blob(Blob::new("image/png".into(), b"abc".to_vec())),
                Part::RedactedThinking { data: "x".into() },
                Part::Custom(Custom {
                    kind: "a.b".into(),
                    data: "1".into(),
                }),
            ],
        };
        log.append(std::slice::from_ref(&user)).unwrap();
        log.append(std::slice::from_ref(&tool)).unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let lines: Vec<serde_json::Value> = file(dir.path())
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            lines[..2],
            [
                serde_json::json!({"version": 1}),
                serde_json::json!({"role": "user", "parts": [
                    {"type": "text", "text": "hi"},
                    {"type": "blob", "mime": "image/png", "sha256": abc},
                    {"type": "redacted-thinking", "data": "x"},
                    {"type": "custom", "custom-type": "a.b", "data": "1"}
                ]}),
            ]
        );
        assert_eq!(lines[2]["parts"][0]["call-id"], "c1");
        assert_eq!(lines[2]["parts"][0]["ext"], serde_json::json!([["mcp.meta", "{}"]]));
        assert_eq!(std::fs::read(dir.path().join("blobs").join(abc)).unwrap(), b"abc");
        assert_eq!(ConversationLog::read(dir.path()).unwrap(), [user, tool]);
    }

    #[test]
    fn appends_survive_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, messages) = ConversationLog::open(dir.path()).unwrap();
        assert!(messages.is_empty());
        log.append(&[text("one"), text("two")]).unwrap();
        log.append(&[text("three")]).unwrap();
        let (mut log, messages) = ConversationLog::open(dir.path()).unwrap();
        assert_eq!(texts(&messages), ["one", "two", "three"]);
        log.append(&[text("four")]).unwrap();
        assert_eq!(
            texts(&ConversationLog::read(dir.path()).unwrap()),
            ["one", "two", "three", "four"]
        );
    }

    #[test]
    fn appends_after_a_replace_follow_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        log.append(&[text("one"), text("two"), text("three")]).unwrap();
        log.replace(&[text("summary")]).unwrap();
        log.append(&[text("four")]).unwrap();
        log.append(&[text("five")]).unwrap();
        assert_eq!(
            texts(&ConversationLog::read(dir.path()).unwrap()),
            ["summary", "four", "five"]
        );
        assert!(!dir.path().join("conversation.jsonl.tmp").exists());
    }

    #[test]
    fn a_torn_last_line_is_dropped_and_the_next_append_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        log.append(&[text("one"), text("two")]).unwrap();
        let mut torn = OpenOptions::new()
            .append(true)
            .open(dir.path().join(CONVERSATION_FILE))
            .unwrap();
        torn.write_all(br#"{"role":"user","parts":[{"type":"te"#).unwrap();
        let (mut log, messages) = ConversationLog::open(dir.path()).unwrap();
        assert_eq!(texts(&messages), ["one", "two"]);
        log.append(&[text("three")]).unwrap();
        assert_eq!(
            texts(&ConversationLog::read(dir.path()).unwrap()),
            ["one", "two", "three"]
        );
        assert_eq!(file(dir.path()).lines().count(), 4);
    }

    #[test]
    fn a_torn_header_is_an_empty_log() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONVERSATION_FILE), b"{\"vers").unwrap();
        let (mut log, messages) = ConversationLog::open(dir.path()).unwrap();
        assert!(messages.is_empty());
        log.append(&[text("one")]).unwrap();
        assert_eq!(texts(&ConversationLog::read(dir.path()).unwrap()), ["one"]);
    }

    #[test]
    fn a_complete_last_line_without_a_newline_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let line = String::from_utf8(serde_json::to_vec(&text("one")).unwrap()).unwrap();
        std::fs::write(dir.path().join(CONVERSATION_FILE), format!("{{\"version\":1}}\n{line}")).unwrap();
        let (mut log, messages) = ConversationLog::open(dir.path()).unwrap();
        assert_eq!(texts(&messages), ["one"]);
        log.append(&[text("two")]).unwrap();
        assert_eq!(texts(&ConversationLog::read(dir.path()).unwrap()), ["one", "two"]);
    }

    #[test]
    fn a_corrupt_line_in_the_middle_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        log.append(&[text("one"), text("two"), text("three")]).unwrap();
        let path = dir.path().join(CONVERSATION_FILE);
        let content =
            file(dir.path()).replacen(r#""role":"user","parts":[{"type":"text","text":"two"}]"#, "garbage", 1);
        std::fs::write(&path, content).unwrap();
        let error = ConversationLog::read(dir.path()).unwrap_err();
        assert!(
            matches!(error, ConversationError::CorruptLine { line: 3, .. }),
            "{error:?}"
        );
        assert!(
            error.to_string().starts_with(&format!(
                "line 3 of the conversation log {} is not a valid message: ",
                path.display()
            )),
            "{error}"
        );
    }

    #[test]
    fn a_bad_or_missing_header_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONVERSATION_FILE);
        let line = String::from_utf8(serde_json::to_vec(&text("one")).unwrap()).unwrap();
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let error = ConversationLog::read(dir.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "the conversation log {} does not start with a version header",
                path.display()
            )
        );
        std::fs::write(&path, "not json\n").unwrap();
        assert!(matches!(
            ConversationLog::read(dir.path()),
            Err(ConversationError::MissingHeader { .. })
        ));
        std::fs::write(&path, "{\"version\":2}\n").unwrap();
        assert!(matches!(
            ConversationLog::read(dir.path()),
            Err(ConversationError::UnknownVersion { version: 2, .. })
        ));
    }

    #[test]
    fn a_missing_or_changed_blob_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        log.append(&[image(b"abc")]).unwrap();
        let hash = Digest::of(b"abc").to_string();
        let blob = dir.path().join(BLOBS_DIR).join(&hash);
        std::fs::write(&blob, b"abd").unwrap();
        let error = ConversationLog::read(dir.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("the conversation's blob {} does not match its hash", blob.display())
        );
        std::fs::remove_file(&blob).unwrap();
        let error = ConversationLog::read(dir.path()).unwrap_err();
        assert!(matches!(&error, ConversationError::MissingBlob { hash: missing, .. } if *missing == hash));
        assert_eq!(
            error.to_string(),
            format!(
                "the conversation's blob {hash} is missing from {}",
                dir.path().join(BLOBS_DIR).join(&hash).display()
            )
        );
    }

    #[test]
    fn a_blob_in_two_messages_is_stored_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        log.append(&[image(b"same")]).unwrap();
        log.append(&[image(b"same"), image(b"other")]).unwrap();
        log.replace(&[image(b"same")]).unwrap();
        let mut stored: Vec<_> = std::fs::read_dir(dir.path().join(BLOBS_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        stored.sort();
        let mut expected = vec![Digest::of(b"same").to_string(), Digest::of(b"other").to_string()];
        expected.sort();
        assert_eq!(stored, expected);
        assert_eq!(ConversationLog::read(dir.path()).unwrap(), [image(b"same")]);
    }

    #[test]
    fn a_failed_append_is_truncated_by_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let (mut log, _) = ConversationLog::open(dir.path()).unwrap();
        log.append(&[text("one")]).unwrap();
        log.dirty = true;
        let mut junk = OpenOptions::new()
            .append(true)
            .open(dir.path().join(CONVERSATION_FILE))
            .unwrap();
        junk.write_all(b"{\"half\n").unwrap();
        log.append(&[text("two")]).unwrap();
        assert_eq!(texts(&ConversationLog::read(dir.path()).unwrap()), ["one", "two"]);
    }

    #[test]
    fn a_session_has_one_lock_holder_until_it_drops_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("s");
        let lock = SessionLock::acquire(&session).unwrap();
        let error = SessionLock::acquire(&session).unwrap_err();
        assert!(matches!(error, SessionLockError::Held { .. }));
        assert_eq!(
            error.to_string(),
            format!("another aw is using the session in {}", session.display())
        );
        drop(lock);
        SessionLock::acquire(&session).unwrap();
    }
}
