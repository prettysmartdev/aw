//! The chat console: the line editor, single keypresses and the two output
//! streams.

use std::borrow::Cow;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use aw_command::{
    Console, ConsoleInfo, Key, OutputStyle, SLASH_COMMANDS, Status, StreamInfo, TerminalError, TerminalStream,
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use futures::future::BoxFuture;
use rustyline::completion::{Completer, FilenameCompleter, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::FileHistory;
use rustyline::validate::Validator;
use rustyline::{
    Cmd, ConditionalEventHandler, Config, Editor, EventContext, EventHandler, KeyEvent, Modifiers, Movement,
    RepeatCount,
};

use crate::render::Painter;

/// The process's terminal.
pub(crate) struct ChatConsole {
    editor: Arc<Mutex<Option<Editor<ChatHelper, FileHistory>>>>,
    history: PathBuf,
    out_style: OutputStyle,
    err_style: OutputStyle,
    painter: Painter,
}

impl ChatConsole {
    /// A console writing with `out_style` and `err_style`, keeping line
    /// history in `history`.
    pub(crate) fn new(out_style: OutputStyle, err_style: OutputStyle, history: &Path) -> Self {
        Self {
            editor: Arc::new(Mutex::new(None)),
            history: history.to_path_buf(),
            out_style,
            err_style,
            painter: Painter::new(err_style),
        }
    }
}

/// A new line editor, with the history in `history`.
fn editor(history: &Path) -> Result<Editor<ChatHelper, FileHistory>, ReadlineError> {
    let config = Config::builder()
        .auto_add_history(true)
        .bracketed_paste(true)
        .max_history_size(1000)?
        .build();
    let mut editor = Editor::with_config(config)?;
    editor.set_helper(Some(ChatHelper::default()));
    editor.bind_sequence(KeyEvent(rustyline::KeyCode::Enter, Modifiers::ALT), Cmd::Newline);
    editor.bind_sequence(KeyEvent::ctrl('J'), Cmd::Newline);
    editor.bind_sequence(
        KeyEvent::ctrl('C'),
        EventHandler::Conditional(Box::new(ClearOrInterrupt)),
    );
    let _ = editor.load_history(history);
    Ok(editor)
}

/// The width of `prompt` without its escape sequences.
fn visible(prompt: &str) -> String {
    let mut plain = String::new();
    let mut chars = prompt.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

fn readline(
    editor: &mut Option<Editor<ChatHelper, FileHistory>>,
    history: &Path,
    prompt: &str,
) -> Result<Option<String>, TerminalError> {
    let editor = match editor {
        Some(editor) => editor,
        None => editor.insert(self::editor(history).map_err(|error| TerminalError::Io(error.to_string()))?),
    };
    if let Some(helper) = editor.helper_mut() {
        helper.prompt = prompt.to_string();
    }
    match editor.readline(&visible(prompt)) {
        Ok(line) => {
            if let Some(dir) = history.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = editor.append_history(history);
            Ok(Some(line))
        }
        Err(ReadlineError::Eof) => Ok(None),
        Err(ReadlineError::Interrupted) => Err(TerminalError::Interrupted),
        Err(error) => Err(TerminalError::Io(error.to_string())),
    }
}

/// Reads one keypress in raw mode.
fn read_key() -> Result<Key, TerminalError> {
    let io_error = |error: io::Error| TerminalError::Io(error.to_string());
    crossterm::terminal::enable_raw_mode().map_err(io_error)?;
    let key = loop {
        let event = match event::read() {
            Ok(event) => event,
            Err(error) => break Err(io_error(error)),
        };
        let Event::Key(key) = event else { continue };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if control => break Err(TerminalError::Interrupted),
            KeyCode::Char('d') if control => break Ok(Key::Escape),
            KeyCode::Char(c) if !control => break Ok(Key::Char(c)),
            KeyCode::Enter => break Ok(Key::Enter),
            KeyCode::Esc => break Ok(Key::Escape),
            _ => {}
        }
    };
    crossterm::terminal::disable_raw_mode().map_err(io_error)?;
    key
}

fn stream_info(style: OutputStyle) -> StreamInfo {
    let columns = style
        .terminal
        .then(|| crossterm::terminal::size().ok().map(|(columns, _)| columns))
        .flatten();
    StreamInfo {
        terminal: style.terminal,
        color: style.color,
        columns,
    }
}

impl Console for ChatConsole {
    fn info(&self) -> ConsoleInfo {
        ConsoleInfo {
            output: stream_info(self.out_style),
            status: stream_info(self.err_style),
            unicode: self.err_style.unicode,
            input_terminal: io::stdin().is_terminal(),
        }
    }

    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        let editor = Arc::clone(&self.editor);
        let history = self.history.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let mut editor = editor.lock().unwrap_or_else(PoisonError::into_inner);
                readline(&mut editor, &history, &prompt)
            })
            .await
            .map_err(|error| TerminalError::Io(error.to_string()))?
        })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        Box::pin(async {
            tokio::task::spawn_blocking(read_key)
                .await
                .map_err(|error| TerminalError::Io(error.to_string()))?
        })
    }

    fn read_input(&self) -> BoxFuture<'static, io::Result<String>> {
        Box::pin(async {
            tokio::task::spawn_blocking(|| {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text)?;
                Ok(text)
            })
            .await
            .map_err(io::Error::other)?
        })
    }

    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
        let written = match stream {
            TerminalStream::Output => {
                let mut stdout = io::stdout().lock();
                stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush())
            }
            TerminalStream::Status => {
                let mut stderr = io::stderr().lock();
                stderr.write_all(text.as_bytes()).and_then(|()| stderr.flush())
            }
        };
        written.map_err(|error| TerminalError::Io(error.to_string()))
    }

    fn status(&self, status: Status) {
        let _ = io::stderr().write_all(self.painter.status(&status).as_bytes());
    }
}

/// Ctrl-C clears a line that has text, and interrupts at an empty one.
struct ClearOrInterrupt;

impl ConditionalEventHandler for ClearOrInterrupt {
    fn handle(&self, _event: &rustyline::Event, _n: RepeatCount, _positive: bool, ctx: &EventContext) -> Option<Cmd> {
        (!ctx.line().is_empty()).then_some(Cmd::Kill(Movement::WholeBuffer))
    }
}

/// Completion of slash commands and file paths, and the styled prompt.
#[derive(Default)]
struct ChatHelper {
    files: FilenameCompleter,
    prompt: String,
}

impl Completer for ChatHelper {
    type Candidate = Pair;

    fn complete(&self, line: &str, pos: usize, ctx: &rustyline::Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
        let typed = &line[..pos];
        if typed.starts_with('/') && !typed.contains(char::is_whitespace) {
            let commands = SLASH_COMMANDS
                .iter()
                .filter(|(command, _)| command.starts_with(typed))
                .map(|(command, _)| Pair {
                    display: (*command).to_string(),
                    replacement: (*command).to_string(),
                })
                .collect::<Vec<_>>();
            if !commands.is_empty() {
                return Ok((0, commands));
            }
        }
        self.files.complete(line, pos, ctx)
    }
}

impl Hinter for ChatHelper {
    type Hint = String;
}

impl Highlighter for ChatHelper {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(&'s self, prompt: &'p str, default: bool) -> Cow<'b, str> {
        if default && visible(&self.prompt) == prompt {
            Cow::Borrowed(&self.prompt)
        } else {
            Cow::Borrowed(prompt)
        }
    }
}

impl Validator for ChatHelper {}

impl rustyline::Helper for ChatHelper {}

#[cfg(test)]
mod tests {
    use rustyline::history::DefaultHistory;

    use super::*;

    #[test]
    fn prompts_lose_their_escapes_for_width() {
        assert_eq!(visible("\x1b[1m›\x1b[0m "), "› ");
        assert_eq!(visible("> "), "> ");
    }

    #[test]
    fn slash_commands_complete() {
        let helper = ChatHelper::default();
        let history = DefaultHistory::new();
        let ctx = rustyline::Context::new(&history);
        let (start, candidates) = helper.complete("/h", 2, &ctx).unwrap();
        assert_eq!(start, 0);
        assert_eq!(
            candidates
                .iter()
                .map(|pair| pair.replacement.as_str())
                .collect::<Vec<_>>(),
            ["/help"]
        );
    }
}
