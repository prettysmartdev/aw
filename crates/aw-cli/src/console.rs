//! The chat console: the line editor, single keypresses and the two output
//! streams.

use std::borrow::Cow;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aw_command::{
    Console, ConsoleInfo, Key, OutputStyle, SLASH_COMMANDS, Status, StatusLine, StreamInfo, TerminalError,
    TerminalStream,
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
use crate::statusline::StatusBlock;

/// The process's terminal.
pub(crate) struct ChatConsole {
    history: PathBuf,
    out_style: OutputStyle,
    err_style: OutputStyle,
    painter: Painter,
    block: Arc<StatusBlock>,
}

impl ChatConsole {
    /// A console writing with `out_style` and `err_style`, keeping line
    /// history in `history` and drawing status lines with `block`.
    pub(crate) fn new(out_style: OutputStyle, err_style: OutputStyle, history: &Path, block: Arc<StatusBlock>) -> Self {
        Self {
            history: history.to_path_buf(),
            out_style,
            err_style,
            painter: Painter::new(err_style),
            block,
        }
    }
}

/// A new line editor, with the history in `history`. Each line gets its own
/// editor: while one exists it holds the SIGINT handler, which aw needs back
/// to stop a turn.
fn editor(history: &Path, block: Arc<StatusBlock>) -> Result<Editor<ChatHelper, FileHistory>, ReadlineError> {
    let config = Config::builder()
        .auto_add_history(true)
        .bracketed_paste(true)
        .max_history_size(1000)?
        .build();
    let mut editor = Editor::with_config(config)?;
    editor.set_helper(Some(ChatHelper {
        block: Some(block),
        ..ChatHelper::default()
    }));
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

fn readline(history: &Path, prompt: &str, block: &Arc<StatusBlock>) -> Result<Option<String>, TerminalError> {
    let mut editor = editor(history, Arc::clone(block)).map_err(|error| TerminalError::Io(error.to_string()))?;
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
            code => {
                if let Some(key) = key_of(code, control) {
                    break Ok(key);
                }
            }
        }
    };
    crossterm::terminal::disable_raw_mode().map_err(io_error)?;
    key
}

/// The key a pressed key code is, if hooks can be told about it.
fn key_of(code: KeyCode, control: bool) -> Option<Key> {
    let named = |name: &str| Some(Key::Named(name.to_string()));
    match code {
        KeyCode::Char(c) if !control => Some(Key::Char(c)),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Escape),
        KeyCode::Tab => Some(Key::Tab),
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Left => Some(Key::Left),
        KeyCode::Right => Some(Key::Right),
        KeyCode::Backspace => named("backspace"),
        KeyCode::Delete => named("delete"),
        KeyCode::Home => named("home"),
        KeyCode::End => named("end"),
        KeyCode::PageUp => named("page-up"),
        KeyCode::PageDown => named("page-down"),
        KeyCode::BackTab => named("back-tab"),
        KeyCode::Insert => named("insert"),
        KeyCode::F(number @ 1..=12) => named(&format!("f{number}")),
        _ => None,
    }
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
        let history = self.history.clone();
        let block = Arc::clone(&self.block);
        Box::pin(async move {
            block.begin_read();
            let line = {
                let block = Arc::clone(&block);
                tokio::task::spawn_blocking(move || readline(&history, &prompt, &block)).await
            };
            block.end_read();
            line.map_err(|error| TerminalError::Io(error.to_string()))?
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
        self.block
            .write(stream, text)
            .map_err(|error| TerminalError::Io(error.to_string()))
    }

    fn status(&self, status: Status) {
        let _ = self.block.write(TerminalStream::Status, &self.painter.status(&status));
    }

    fn status_lines(&self, lines: Vec<StatusLine>) {
        self.block.set(lines);
    }
}

/// Ctrl-C clears a line that has text, and interrupts at an empty one.
struct ClearOrInterrupt;

impl ConditionalEventHandler for ClearOrInterrupt {
    fn handle(&self, _event: &rustyline::Event, _n: RepeatCount, _positive: bool, ctx: &EventContext) -> Option<Cmd> {
        (!ctx.line().is_empty()).then_some(Cmd::Kill(Movement::WholeBuffer))
    }
}

/// Completion of slash commands and file paths, the styled prompt, and the
/// status lines under the input.
#[derive(Default)]
struct ChatHelper {
    files: FilenameCompleter,
    prompt: String,
    block: Option<Arc<StatusBlock>>,
}

/// The status lines, shown as the editor's hint so it redraws them with the
/// input. They complete nothing.
struct StatusHint(String);

impl rustyline::hint::Hint for StatusHint {
    fn display(&self) -> &str {
        &self.0
    }

    fn completion(&self) -> Option<&str> {
        None
    }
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
    type Hint = StatusHint;

    fn hint(&self, _line: &str, _pos: usize, _ctx: &rustyline::Context<'_>) -> Option<StatusHint> {
        self.block.as_ref()?.hint().map(StatusHint)
    }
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
    fn keys_for_pickers() {
        assert_eq!(key_of(KeyCode::Char('y'), false), Some(Key::Char('y')));
        assert_eq!(key_of(KeyCode::Char('y'), true), None);
        assert_eq!(key_of(KeyCode::Tab, false), Some(Key::Tab));
        assert_eq!(key_of(KeyCode::Down, false), Some(Key::Down));
        assert_eq!(key_of(KeyCode::Backspace, false), Some(Key::Named("backspace".into())));
        assert_eq!(key_of(KeyCode::F(5), false), Some(Key::Named("f5".into())));
        assert_eq!(key_of(KeyCode::F(13), false), None);
        assert!(
            key_of(KeyCode::PageUp, false)
                .is_some_and(|key| matches!(key, Key::Named(name) if Key::NAMED.contains(&name.as_str())))
        );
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
