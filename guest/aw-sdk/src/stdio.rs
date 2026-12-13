//! Stdin and stdout as lines through `aw:host/stdio`, for the hook that
//! speaks a protocol in stdio mode (`aw -s`), such as Open Responses.
//!
//! In stdio mode stdout is a data channel: only [`write_line`] writes it,
//! and the terminal's writes and aw's diagnostics go to stderr. A hook uses
//! this only with the grant `permissions = { stdio = true }`; ask for it
//! with `permissions(stdio)`. Outside stdio mode every call fails with
//! [`StdioError::Unavailable`].
//!
//! ```no_run
//! # async fn demo() -> Result<(), aw::stdio::StdioError> {
//! while let Some(line) = aw::stdio::read_line().await? {
//!     aw::stdio::write_line(&format!("{{\"echo\":{}}}", line.len())).await?;
//! }
//! # Ok(())
//! # }
//! ```

use std::fmt;

use crate::bindings::aw::host::stdio as host;

/// Why a stdio call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StdioError {
    /// The session is not in stdio mode (`aw -s`).
    Unavailable,
    /// The hook is not granted `stdio = true`.
    Denied,
    /// The line is not one line of UTF-8: a written line holds `\n` or
    /// `\r`, or a read line was too long or not UTF-8 and was skipped.
    Invalid(String),
    /// Standard output is closed.
    Closed,
}

impl fmt::Display for StdioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StdioError::Unavailable => f.write_str("stdio is only available in `aw -s`"),
            StdioError::Denied => f.write_str("the hook is not granted `stdio = true`"),
            StdioError::Invalid(message) => f.write_str(message),
            StdioError::Closed => f.write_str("stdout is closed"),
        }
    }
}

impl std::error::Error for StdioError {}

impl From<StdioError> for crate::Error {
    fn from(error: StdioError) -> Self {
        match error {
            StdioError::Denied => crate::Error::Denied(error.to_string()),
            StdioError::Invalid(message) => crate::Error::InvalidInput(message),
            other => crate::Error::Failed(other.to_string()),
        }
    }
}

fn error(error: host::Error) -> StdioError {
    match error {
        host::Error::Unavailable => StdioError::Unavailable,
        host::Error::Denied => StdioError::Denied,
        host::Error::Invalid(message) => StdioError::Invalid(message),
        host::Error::Closed => StdioError::Closed,
    }
}

/// The next line of stdin, without its line ending; `None` at the end of
/// input, or once aw was asked to stop (Ctrl-C, `SIGTERM`).
pub async fn read_line() -> Result<Option<String>, StdioError> {
    host::read_line().await.map_err(error)
}

/// Writes `line` and a newline to stdout and flushes it. `line` holds no
/// `\n` or `\r`: serialise JSON compactly.
pub async fn write_line(line: &str) -> Result<(), StdioError> {
    host::write_line(line.to_string()).await.map_err(error)
}
