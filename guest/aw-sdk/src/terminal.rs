//! The user's terminal through `aw:host/terminal`, for input and output
//! hooks.
//!
//! The host owns the terminal: it edits lines, knows the width and colour
//! support of each stream, and turns Ctrl-C into [`interrupted`].

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bindings::aw::host::terminal as host;
pub use crate::bindings::aw::host::terminal::{Info, Key, StreamInfo};

/// Why a terminal operation failed.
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
    host::get_info()
}

/// Reads one message with the host's line editor, showing `prompt`. `None`
/// means the input has ended and the session should end.
pub async fn read_line(prompt: &str) -> Result<Option<String>, TerminalError> {
    host::read_line(prompt.to_string()).await
}

/// Reads a single keypress. If nobody can answer, the host ends the session
/// with an error telling the user to run in a terminal.
pub async fn read_key() -> Result<Key, TerminalError> {
    host::read_key().await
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
