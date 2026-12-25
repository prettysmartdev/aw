//! `aw:host/stdio`: stdin and stdout as lines, for the hook that speaks a
//! protocol in stdio mode (`aw -s`), behind the [`Terminal`]'s stdio
//! methods.
//!
//! The grant is checked first, then the mode: a hook without
//! `stdio = true` is denied in every mode, and a granted hook outside stdio
//! mode is told it is unavailable. The user is told each once per
//! instance.

use std::sync::Arc;

use wasmtime::component::{Accessor, HasSelf};

use crate::bindings::stdio::{self, Error};
use crate::error::{Denial, DeniedCapability};
use crate::host::Terminal;
use crate::sandbox::HookCtx;
use crate::session::SessionEvent;

/// The longest line stdio mode accepts, in bytes: a request carrying a
/// base64 image fits.
pub const MAX_STDIO_LINE: usize = 16 * 1024 * 1024;

/// Why a stdio line could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StdioError {
    /// The session is not in stdio mode.
    #[error("stdio is only available in `aw -s`")]
    Unavailable,
    /// A line of stdin is longer than [`MAX_STDIO_LINE`]: it was read to
    /// its end and dropped.
    #[error("a line of stdin is longer than {} MiB; it was skipped", MAX_STDIO_LINE / (1024 * 1024))]
    InputTooLong,
    /// A line of stdin is not UTF-8: it was dropped.
    #[error("a line of stdin is not UTF-8; it was skipped")]
    InputNotUtf8,
    /// Standard input could not be read.
    #[error("could not read stdin: {cause}")]
    InputFailed {
        /// The I/O error.
        cause: String,
    },
    /// A line for stdout is longer than [`MAX_STDIO_LINE`].
    #[error("a line of stdout is longer than {} MiB", MAX_STDIO_LINE / (1024 * 1024))]
    OutputTooLong,
    /// A line for stdout holds a line ending.
    #[error("a line holds no `\\n` or `\\r`")]
    OutputNotOneLine,
    /// Standard output is closed or could not be written.
    #[error("stdout is closed")]
    Closed,
}

/// Whether `line` fits in one protocol line without a line ending.
pub(crate) fn check_line(line: &str) -> Result<(), StdioError> {
    if line.len() > MAX_STDIO_LINE {
        return Err(StdioError::OutputTooLong);
    }
    if line.contains(['\n', '\r']) {
        return Err(StdioError::OutputNotOneLine);
    }
    Ok(())
}

fn wit_error(error: StdioError) -> Error {
    match error {
        StdioError::Unavailable => Error::Unavailable,
        StdioError::Closed => Error::Closed,
        StdioError::InputTooLong
        | StdioError::InputNotUtf8
        | StdioError::InputFailed { .. }
        | StdioError::OutputTooLong
        | StdioError::OutputNotOneLine => Error::Invalid(error.to_string()),
    }
}

/// The session's terminal, if the hook is granted stdio and the session is
/// in stdio mode.
fn granted<T>(accessor: &Accessor<T, HasSelf<HookCtx>>) -> Result<Arc<dyn Terminal>, Error> {
    accessor.with(|mut access| {
        let ctx = access.get();
        let capability = if !ctx.stdio {
            DeniedCapability::Stdio
        } else if !ctx.services.terminal.info().stdio {
            DeniedCapability::StdioUnavailable
        } else {
            return Ok(Arc::clone(&ctx.services.terminal));
        };
        let error = match capability {
            DeniedCapability::Stdio => Error::Denied,
            _ => Error::Unavailable,
        };
        if !std::mem::replace(&mut ctx.stdio_denied, true) {
            let _ = ctx.services.events.send(SessionEvent::Denied(Denial {
                hook: ctx.hook.clone(),
                capability,
            }));
        }
        Err(error)
    })
}

impl stdio::Host for HookCtx {}

impl<T> stdio::HostWithStore<T> for HasSelf<HookCtx> {
    async fn read_line(accessor: &Accessor<T, Self>) -> Result<Option<String>, Error> {
        let terminal = granted(accessor)?;
        terminal.read_data_line().await.map_err(wit_error)
    }

    async fn write_line(accessor: &Accessor<T, Self>, line: String) -> Result<(), Error> {
        let terminal = granted(accessor)?;
        check_line(&line).map_err(wit_error)?;
        terminal.write_data_line(&line).map_err(wit_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_holds_no_line_ending() {
        assert_eq!(check_line(r#"{"type":"response.created"}"#), Ok(()));
        assert_eq!(check_line("a\nb"), Err(StdioError::OutputNotOneLine));
        assert_eq!(check_line("a\r"), Err(StdioError::OutputNotOneLine));
    }

    #[test]
    fn stdout_limits_the_encoded_bytes_before_writing() {
        let mut line = "é".repeat(MAX_STDIO_LINE / 2);
        assert_eq!(check_line(&line), Ok(()));
        line.push('a');
        assert_eq!(check_line(&line), Err(StdioError::OutputTooLong));
    }

    #[test]
    fn a_hook_is_told_what_is_wrong_with_a_line() {
        let told = |error: StdioError| match wit_error(error) {
            Error::Invalid(message) => message,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            told(StdioError::InputTooLong),
            "a line of stdin is longer than 16 MiB; it was skipped"
        );
        assert_eq!(
            told(StdioError::InputNotUtf8),
            "a line of stdin is not UTF-8; it was skipped"
        );
        let cause = "Input/output error (os error 5)".to_string();
        assert_eq!(
            told(StdioError::InputFailed { cause }),
            "could not read stdin: Input/output error (os error 5)"
        );
        assert_eq!(
            told(StdioError::OutputTooLong),
            "a line of stdout is longer than 16 MiB"
        );
        assert_eq!(told(StdioError::OutputNotOneLine), r"a line holds no `\n` or `\r`");
    }
}
