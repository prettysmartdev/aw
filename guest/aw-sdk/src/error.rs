//! [`Error`]: why a hook call failed.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Why a hook call failed. Every hook function returns [`Result`].
///
/// Pick the case that tells the caller what to do: a driver shows the error
/// and goes on; `aw-model-retry` retries [`Error::Unavailable`].
///
/// ```
/// fn parse(text: &str) -> aw::Result<u32> {
///     text.parse().map_err(|_| aw::Error::InvalidInput(format!("`{text}` is not a number")))
/// }
/// assert_eq!(parse("x").unwrap_err().to_string(), "invalid input: `x` is not a number");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Error {
    /// The hook does not support this call.
    Unsupported,
    /// The call's input was not acceptable.
    InvalidInput(String),
    /// A backend such as a model provider failed.
    Backend(String),
    /// A capability or policy refused the call.
    Denied(String),
    /// The hook that should have answered trapped, ran out of memory or
    /// exceeded its deadline. Only the host reports this.
    Failed(String),
    /// A backend is temporarily unavailable: rate limited, overloaded or
    /// unreachable. Trying again later may succeed.
    Unavailable(String),
}

/// The result of a hook function.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Whether trying the same call again later may succeed.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Error::Unavailable(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => f.write_str("not supported"),
            Error::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Error::Backend(message) | Error::Denied(message) | Error::Failed(message) | Error::Unavailable(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::InvalidInput(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_read_as_sentences() {
        assert_eq!(Error::Backend("the API failed".into()).to_string(), "the API failed");
        assert_eq!(Error::Unsupported.to_string(), "not supported");
        assert!(Error::Unavailable("overloaded".into()).is_retryable());
        assert!(!Error::Denied("no".into()).is_retryable());
    }
}
