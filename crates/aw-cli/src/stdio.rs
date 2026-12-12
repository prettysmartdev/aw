//! The console of stdio mode (`aw -s`): stdin and stdout are the line
//! protocol of the hook granted `stdio`, and everything else goes to stderr.
//! Nothing is drawn and no line or key is read from a person.

use std::io::{self, Write};
use std::sync::Arc;

use aw_command::{
    Console, ConsoleInfo, Key, MAX_STDIO_LINE, Status, StatusLine, StdioError, StreamInfo, Suggestion, TerminalError,
    TerminalStream,
};
use futures::future::BoxFuture;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

/// Standard input, read one line at a time by whoever holds it.
type Input = Arc<Mutex<BufReader<tokio::io::Stdin>>>;

/// The process's stdin and stdout as lines.
pub(crate) struct StdioConsole {
    input: Input,
}

impl StdioConsole {
    pub(crate) fn new() -> Self {
        Self {
            input: Arc::new(Mutex::new(BufReader::new(tokio::io::stdin()))),
        }
    }
}

const PLAIN: StreamInfo = StreamInfo {
    terminal: false,
    color: false,
    columns: None,
};

fn write_stderr(text: &str) {
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes()).and_then(|()| stderr.flush());
}

impl Console for StdioConsole {
    fn info(&self) -> ConsoleInfo {
        ConsoleInfo {
            output: PLAIN,
            status: PLAIN,
            unicode: false,
            input_terminal: false,
        }
    }

    fn read_line(
        &self,
        _prompt: String,
        _suggestion: Option<Suggestion>,
    ) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        Box::pin(async { Ok(None) })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        Box::pin(async { Err(TerminalError::Unavailable) })
    }

    fn read_input(&self) -> BoxFuture<'static, io::Result<String>> {
        Box::pin(async { Ok(String::new()) })
    }

    fn write(&self, _stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
        write_stderr(text);
        Ok(())
    }

    fn status(&self, status: Status) {
        if let Some(line) = aw_command::status_line(&status) {
            write_stderr(&line);
        }
    }

    fn status_lines(&self, _lines: Vec<StatusLine>) {}

    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        let input = Arc::clone(&self.input);
        Box::pin(async move {
            let mut input = input.lock().await;
            read_line(&mut *input, MAX_STDIO_LINE).await
        })
    }

    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(line.as_bytes())
            .and_then(|()| stdout.write_all(b"\n"))
            .and_then(|()| stdout.flush())
            .map_err(|_| StdioError::Closed)
    }
}

/// The next line of `input` without its line ending (`\n` or `\r\n`);
/// `None` at the end of input. A line longer than `max` bytes, or not
/// UTF-8, is read to its end and refused.
async fn read_line<R: AsyncBufRead + Unpin>(input: &mut R, max: usize) -> Result<Option<String>, StdioError> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let buffer = input
            .fill_buf()
            .await
            .map_err(|error| StdioError::Invalid(format!("could not read stdin: {error}")))?;
        if buffer.is_empty() {
            if line.is_empty() && !too_long {
                return Ok(None);
            }
            break;
        }
        let (taken, ended) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(end) => (end + 1, true),
            None => (buffer.len(), false),
        };
        if !too_long {
            line.extend_from_slice(&buffer[..taken]);
            if line.len() > max + 2 {
                too_long = true;
                line = Vec::new();
            }
        }
        input.consume(taken);
        if ended {
            break;
        }
    }
    if too_long {
        return Err(StdioError::Invalid(format!(
            "a line of stdin is longer than {} MiB; it was skipped",
            max / (1024 * 1024)
        )));
    }
    if line.ends_with(b"\n") {
        line.pop();
    }
    if line.ends_with(b"\r") {
        line.pop();
    }
    if line.len() > max {
        return Err(StdioError::Invalid(format!(
            "a line of stdin is longer than {} MiB; it was skipped",
            max / (1024 * 1024)
        )));
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| StdioError::Invalid("a line of stdin is not UTF-8; it was skipped".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8], max: usize) -> Vec<Result<Option<String>, StdioError>> {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            let mut reader = BufReader::with_capacity(4, input);
            let mut out = Vec::new();
            loop {
                let line = read_line(&mut reader, max).await;
                let end = line == Ok(None);
                out.push(line);
                if end {
                    return out;
                }
            }
        })
    }

    #[test]
    fn lines_lose_their_endings_and_the_last_needs_none() {
        assert_eq!(
            lines(b"one\r\ntwo\n\nthree", 64),
            [
                Ok(Some("one".into())),
                Ok(Some("two".into())),
                Ok(Some(String::new())),
                Ok(Some("three".into())),
                Ok(None)
            ]
        );
    }

    #[test]
    fn long_and_invalid_lines_are_skipped_and_reading_goes_on() {
        let read = lines(b"0123456789abcdef\nok\n\xff\xfe\nend\n", 8);
        assert!(matches!(&read[0], Err(StdioError::Invalid(message)) if message.contains("longer")));
        assert_eq!(read[1], Ok(Some("ok".into())));
        assert!(matches!(&read[2], Err(StdioError::Invalid(message)) if message.contains("UTF-8")));
        assert_eq!(read[3], Ok(Some("end".into())));
        assert_eq!(read[4], Ok(None));
    }
}
