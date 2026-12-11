//! The user's terminal through `aw:host/terminal`, for input and output
//! hooks.
//!
//! The host owns the terminal: it edits lines, knows the width and colour
//! support of each stream, and turns Ctrl-C into [`interrupted`].

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bindings::aw::host::terminal as host;

/// How text written to one stream may be decorated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StreamInfo {
    /// Whether the stream is a terminal. Spinners, cursor movement and
    /// redrawing are allowed only then.
    pub terminal: bool,
    /// Whether to use colour.
    pub color: bool,
    /// The width to wrap text at, when the stream is a terminal.
    pub columns: Option<u16>,
}

/// What the user's terminal supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Info {
    /// Standard output, where [`write`] goes.
    pub output: StreamInfo,
    /// Standard error, where [`write_status`] goes.
    pub status: StreamInfo,
    /// Whether symbols may use Unicode rather than their ASCII fallbacks.
    pub unicode: bool,
    /// Whether a person can answer [`read_key`]. False when input comes from
    /// a pipe.
    pub interactive: bool,
    /// Whether the user chats: [`read_line`] reads from the person at the
    /// terminal. False for a one-shot run, where a failed turn ends the run.
    pub chat: bool,
}

/// A key the user pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Key {
    /// A character.
    Char(char),
    /// Enter.
    Enter,
    /// Escape, or Ctrl-D.
    Escape,
}

impl From<host::StreamInfo> for StreamInfo {
    fn from(info: host::StreamInfo) -> Self {
        Self {
            terminal: info.terminal,
            color: info.color,
            columns: info.columns,
        }
    }
}

impl From<host::Info> for Info {
    fn from(info: host::Info) -> Self {
        Self {
            output: info.output.into(),
            status: info.status.into(),
            unicode: info.unicode,
            interactive: info.interactive,
            chat: info.chat,
        }
    }
}

impl From<host::Key> for Key {
    fn from(key: host::Key) -> Self {
        match key {
            host::Key::Char(c) => Key::Char(c),
            host::Key::Enter => Key::Enter,
            host::Key::Escape => Key::Escape,
        }
    }
}

/// Why a terminal operation failed.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalError {
    /// The user pressed Ctrl-C.
    Interrupted,
    /// The terminal could not be read or written.
    Io(String),
}

impl fmt::Display for TerminalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TerminalError::Interrupted => f.write_str("interrupted"),
            TerminalError::Io(message) => write!(f, "terminal: {message}"),
        }
    }
}

impl std::error::Error for TerminalError {}

impl From<TerminalError> for crate::Error {
    fn from(error: TerminalError) -> Self {
        crate::Error::Backend(error.to_string())
    }
}

/// What the terminal supports: whether each stream is a terminal, its width
/// and colour, Unicode, and whether a person can answer questions.
pub fn info() -> Info {
    host::get_info().into()
}

/// Reads one message with the host's line editor, showing `prompt`. `None`
/// means the input has ended and the session should end.
pub async fn read_line(prompt: &str) -> Result<Option<String>, TerminalError> {
    host::read_line(prompt.to_string()).await
}

/// Reads a single keypress. If nobody can answer, the host ends the session
/// with an error telling the user to run in a terminal.
pub async fn read_key() -> Result<Key, TerminalError> {
    host::read_key().await.map(Into::into)
}

/// Writes `text` to standard output: the answer.
pub async fn write(text: &str) -> Result<(), TerminalError> {
    host::write(text.to_string()).await
}

/// Writes `text` to standard error: progress, status and questions.
pub async fn write_status(text: &str) -> Result<(), TerminalError> {
    host::write_status(text.to_string()).await
}

/// Completes when the user interrupts the current turn with Ctrl-C.
pub async fn interrupted() {
    host::interrupted().await;
}
