//! The chat console: the line editor, single keypresses and the two output
//! streams.

use std::borrow::Cow;
use std::io::{self, IsTerminal, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aw_command::{
    Console, ConsoleInfo, ConsoleSettings, Key, LineStart, NamedKey, OutputStyle, SlashCommands, Status, StatusLine,
    StreamInfo, TerminalError, TerminalStream, TurnInput, TurnSink,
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
    Cmd, ColorMode, ConditionalEventHandler, Config, Editor, EventContext, EventHandler, KeyEvent, Modifiers, Movement,
    RepeatCount,
};

use crate::render::Painter;
use crate::statusline::{QueuedLine, StatusBlock};
use crate::turninput::{LineBuffer, TurnRow};

/// The process's terminal.
pub(crate) struct ChatConsole {
    settings: Arc<std::sync::Mutex<ConsoleSettings>>,
    out_style: OutputStyle,
    err_style: OutputStyle,
    painter: Painter,
    block: Arc<StatusBlock>,
    /// Whether stdin was a terminal when aw started: one that is gone since
    /// no longer says that it was one.
    input_terminal: bool,
}

impl ChatConsole {
    /// A console writing with `out_style` and `err_style`, reading lines
    /// as `settings` say and drawing status lines with `block`.
    pub(crate) fn new(
        out_style: OutputStyle,
        err_style: OutputStyle,
        settings: ConsoleSettings,
        block: Arc<StatusBlock>,
    ) -> Self {
        Self {
            settings: Arc::new(std::sync::Mutex::new(settings)),
            out_style,
            err_style,
            painter: Painter::new(err_style),
            block,
            input_terminal: io::stdin().is_terminal(),
        }
    }
}

/// A new line editor, set up as `settings` say. Each line gets its own
/// editor: while one exists it holds the SIGINT handler, which aw needs back
/// to stop a turn.
fn editor(
    settings: &ConsoleSettings,
    block: Arc<StatusBlock>,
    pending: Option<Arc<Pending>>,
) -> Result<Editor<ChatHelper, FileHistory>, ReadlineError> {
    // aw decides colour (`--color`, NO_COLOR, the terminal) and styles the
    // prompt to match; rustyline must not decide again, or NO_COLOR with
    // `--color always` would lose the styled prompt.
    let config = Config::builder()
        .color_mode(ColorMode::Forced)
        .auto_add_history(true)
        .bracketed_paste(true)
        .max_history_size(settings.history_size)?
        .build();
    let mut editor = Editor::with_config(config)?;
    editor.set_helper(Some(ChatHelper {
        block: Some(block),
        commands: settings.commands.clone(),
        pending: pending.clone(),
        ..ChatHelper::default()
    }));
    if let Some(pending) = pending {
        // Tab in the empty line takes the suggestion as typed text; with
        // anything typed, it completes as usual.
        editor.bind_sequence(
            KeyEvent(rustyline::KeyCode::Tab, Modifiers::NONE),
            EventHandler::Conditional(Box::new(TakeSuggestion(pending))),
        );
    }
    editor.bind_sequence(KeyEvent(rustyline::KeyCode::Enter, Modifiers::ALT), Cmd::Newline);
    editor.bind_sequence(KeyEvent::ctrl('J'), Cmd::Newline);
    editor.bind_sequence(
        KeyEvent::ctrl('C'),
        EventHandler::Conditional(Box::new(ClearOrInterrupt)),
    );
    let _ = editor.load_history(&settings.history);
    Ok(editor)
}

/// The width of `prompt` without its escape sequences.
pub(crate) fn visible(prompt: &str) -> String {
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
    settings: &ConsoleSettings,
    prompt: &str,
    block: &Arc<StatusBlock>,
    pending: Option<Arc<Pending>>,
    initial: &str,
) -> Result<Option<String>, TerminalError> {
    // Without its terminal the line editor would read stdin as a file, or
    // report the end of input as Ctrl-D does.
    let failed = |error: ReadlineError| {
        let gone = match &error {
            ReadlineError::Io(error) => crate::keys::gone(error),
            // Also what the line editor makes of an end of file.
            #[cfg(unix)]
            ReadlineError::Errno(errno) => crate::keys::gone(&(*errno).into()),
            _ => false,
        };
        if gone || crate::keys::closed() {
            TerminalError::Closed
        } else {
            TerminalError::Io(error.to_string())
        }
    };
    if crate::keys::closed() {
        return Err(TerminalError::Closed);
    }
    let mut editor = editor(settings, Arc::clone(block), pending).map_err(failed)?;
    if let Some(helper) = editor.helper_mut() {
        helper.prompt = prompt.to_string();
    }
    match editor.readline_with_initial(&visible(prompt), (initial, "")) {
        Ok(line) => {
            let _ = editor.append_history(&settings.history);
            Ok(Some(line))
        }
        Err(ReadlineError::Eof) if !crate::keys::closed() => Ok(None),
        Err(ReadlineError::Interrupted) => Err(TerminalError::Interrupted),
        Err(error) => Err(failed(error)),
    }
}

/// How long [`drain_typed_ahead`] waits to learn that nothing more is
/// buffered.
const TYPED_AHEAD_POLL: Duration = Duration::from_millis(1);

/// Takes the keys already typed out of the terminal's buffer, in raw mode,
/// when a question opens: typed before it was shown, they were not meant
/// as its answer. With the turn's input row open in `block` their text goes
/// into the row; otherwise they are dropped. Whether Ctrl-C was among them.
pub(crate) fn drain_typed_ahead(block: Option<&StatusBlock>) -> io::Result<bool> {
    let mut interrupted = false;
    // Not zero: crossterm's terminal reader never looks at the terminal
    // when it is given no time at all.
    while crate::keys::ready(TYPED_AHEAD_POLL)? {
        let event = event::read()?;
        let in_row =
            block.and_then(|block| block.edit_input(|line| crate::turninput::apply_typed_ahead(&event, Some(line))));
        interrupted |= in_row.unwrap_or_else(|| crate::turninput::apply_typed_ahead(&event, None));
    }
    Ok(interrupted)
}

/// Takes the keys already typed out of the terminal's buffer before aw
/// shows a question of its own, so none of them answers it: their text goes
/// into the turn's input row when one is open in `block`. Whether Ctrl-C
/// was among them.
pub(crate) fn take_typed_ahead(block: &Arc<StatusBlock>) -> io::Result<bool> {
    let _question = Question::begin(block);
    crate::turninput::enable_raw()?;
    let interrupted = drain_typed_ahead(Some(block));
    if !block.input_open() {
        crate::turninput::disable_raw()?;
    }
    interrupted
}

/// Reads one keypress in raw mode. Raw mode stays on when the turn's input
/// row is open in `block`: the row needs it, and takes the keys back after.
/// The keys typed before the question was shown are gone by now: the input
/// row took them, or [`StatusBlock::write_hook`] discarded them before it
/// showed the question's text. [`TerminalError::Closed`] once the terminal
/// is gone, also when it goes while the question waits.
fn read_key(block: &StatusBlock) -> Result<Key, TerminalError> {
    if crate::keys::closed() {
        return Err(TerminalError::Closed);
    }
    crate::turninput::enable_raw().map_err(|error| crate::keys::failed(&error))?;
    let key = loop {
        let event = match crate::keys::read() {
            Ok(event) => event,
            Err(error) => break Err(crate::keys::failed(&error)),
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
    // A terminal that is gone has no mode to restore.
    if key != Err(TerminalError::Closed) && !block.input_open() {
        crate::turninput::disable_raw().map_err(|error| crate::keys::failed(&error))?;
    }
    key
}

/// The key a pressed key code is, if hooks can be told about it.
fn key_of(code: KeyCode, control: bool) -> Option<Key> {
    let named = |key: NamedKey| Some(Key::Named(key));
    match code {
        KeyCode::Char(c) if !control => Some(Key::Char(c)),
        // Raw mode is off between reads, so an Enter typed then reaches
        // the terminal as a line feed, which reads as Ctrl-J.
        KeyCode::Enter | KeyCode::Char('j') => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Escape),
        KeyCode::Tab => Some(Key::Tab),
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Left => Some(Key::Left),
        KeyCode::Right => Some(Key::Right),
        KeyCode::Backspace => named(NamedKey::Backspace),
        KeyCode::Delete => named(NamedKey::Delete),
        KeyCode::Home => named(NamedKey::Home),
        KeyCode::End => named(NamedKey::End),
        KeyCode::PageUp => named(NamedKey::PageUp),
        KeyCode::PageDown => named(NamedKey::PageDown),
        KeyCode::BackTab => named(NamedKey::BackTab),
        KeyCode::Insert => named(NamedKey::Insert),
        KeyCode::F(number) => NamedKey::function(number).map(Key::Named),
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
            input_terminal: self.input_terminal,
        }
    }

    fn read_line(&self, prompt: String, start: LineStart) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        let (suggestion, initial) = starting(start);
        let settings = self
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let block = Arc::clone(&self.block);
        // A suggestion is drawn only where the line editor draws hints.
        let pending = suggestion.filter(|_| self.err_style.terminal).map(|suggestion| {
            Arc::new(Pending {
                shown: self.painter.suggestion(&suggestion.text, suggestion.key),
                text: suggestion.text,
                dismissed: AtomicBool::new(false),
            })
        });
        Box::pin(async move {
            block.begin_read();
            let line = {
                let block = Arc::clone(&block);
                tokio::task::spawn_blocking(move || readline(&settings, &prompt, &block, pending, &initial)).await
            };
            block.end_read();
            line.map_err(|error| TerminalError::Io(error.to_string()))?
        })
    }

    fn turn_input(&self, prompt: String, text: String, sink: TurnSink) -> Box<dyn TurnInput> {
        // An input row needs a terminal to read keys from and draw on.
        if !self.err_style.terminal || !self.input_terminal {
            return Box::new(Typed(text));
        }
        match TurnRow::start(Arc::clone(&self.block), &prompt, &text, sink) {
            Some(row) => Box::new(row),
            None => Box::new(Typed(text)),
        }
    }

    fn queued(&self, lines: Vec<String>) {
        let commands = self
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .commands
            .clone();
        self.block.set_queued(queued_lines(lines, &commands));
    }

    fn taken(&self, prompt: &str, lines: Vec<String>) {
        // As the line editor leaves a line it read: the prompt, the line.
        for line in lines {
            let _ = self.block.write_line(
                TerminalStream::Output,
                &format!("{prompt}{}\n", without_controls(&line)),
            );
        }
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        let block = Arc::clone(&self.block);
        Box::pin(async move {
            // The turn's input row hides and stops reading keys, so they all
            // go to the question, and comes back once it is answered.
            tokio::task::spawn_blocking(move || {
                let _question = Question::begin(&block);
                read_key(&block)
            })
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
        let style = match stream {
            TerminalStream::Output => self.out_style,
            TerminalStream::Status => self.err_style,
        };
        self.block.write_hook(stream, text).map_err(|error| {
            if style.terminal && crate::keys::gone(&error) {
                TerminalError::Closed
            } else {
                TerminalError::Io(error.to_string())
            }
        })
    }

    fn status(&self, status: Status) {
        let _ = self.block.write(TerminalStream::Status, &self.painter.status(&status));
    }

    fn status_lines(&self, lines: Vec<StatusLine>) {
        self.block.set(lines);
    }

    fn live_order(&self, hooks: Vec<String>) {
        self.block.set_live_order(hooks);
    }

    fn live_lines(&self, hook: &str, lines: Vec<String>) {
        self.block.set_live(hook, lines);
    }

    fn clear_live_lines(&self) {
        self.block.clear_live();
    }

    fn commands(&self, commands: SlashCommands) {
        self.settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .commands = commands;
    }
}

/// `line` as the terminal shows it: a line of `--message` may hold control
/// characters that the line editor would never have taken.
fn without_controls(line: &str) -> String {
    LineBuffer::new(line).text().to_string()
}

/// How a line starts: its suggestion, and the text the editor starts with. A
/// line that starts with text has no suggestion: the text takes its place.
fn starting(start: LineStart) -> (Option<aw_command::Suggestion>, String) {
    match start {
        LineStart::Empty => (None, String::new()),
        LineStart::Suggested(suggestion) => (Some(suggestion), String::new()),
        LineStart::Text(text) => (None, text),
    }
}

/// No input row: what was typed before comes back as it was.
struct Typed(String);

impl TurnInput for Typed {
    fn stop(self: Box<Self>) -> String {
        self.0
    }
}

/// `lines` as shown queued: a line that starts with a slash command its input
/// hook declares shows that command's summary. The console looks it up and
/// never writes command text of its own.
pub(crate) fn queued_lines(lines: Vec<String>, commands: &SlashCommands) -> Vec<QueuedLine> {
    lines
        .into_iter()
        .map(|text| {
            let summary = text
                .split_whitespace()
                .next()
                .filter(|word| word.starts_with('/'))
                .and_then(|word| commands.all().iter().find(|command| command.name == word))
                .map(|command| command.summary.clone())
                .filter(|summary| !summary.is_empty());
            QueuedLine { text, summary }
        })
        .collect()
}

/// A question reading keys, from [`StatusBlock::begin_question`] until it is
/// dropped, however the read ends.
struct Question<'b>(&'b Arc<StatusBlock>);

impl<'b> Question<'b> {
    fn begin(block: &'b Arc<StatusBlock>) -> Self {
        block.begin_question();
        Self(block)
    }
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        self.0.end_question();
    }
}

/// Ctrl-C clears a line that has text, and interrupts at an empty one.
struct ClearOrInterrupt;

impl ConditionalEventHandler for ClearOrInterrupt {
    fn handle(&self, _event: &rustyline::Event, _n: RepeatCount, _positive: bool, ctx: &EventContext) -> Option<Cmd> {
        (!ctx.line().is_empty()).then_some(Cmd::Kill(Movement::WholeBuffer))
    }
}

/// A suggested message, shown in the empty line until the user types.
struct Pending {
    /// The message.
    text: String,
    /// How it is drawn: dim, with the key that takes it.
    shown: String,
    /// Whether the user typed, so it is gone for this line.
    dismissed: AtomicBool,
}

impl Pending {
    /// What to draw after the cursor in `line`: the suggestion while the
    /// line is empty and nothing was typed, else nothing from now on.
    fn placeholder(&self, line: &str) -> Option<&str> {
        if !line.is_empty() {
            self.dismissed.store(true, Ordering::Relaxed);
        }
        (!self.dismissed.load(Ordering::Relaxed)).then_some(self.shown.as_str())
    }
}

/// Tab in the empty line, while the suggestion shows, puts its text in the
/// line. Otherwise Tab does what it always does.
struct TakeSuggestion(Arc<Pending>);

impl ConditionalEventHandler for TakeSuggestion {
    fn handle(&self, _event: &rustyline::Event, _n: RepeatCount, _positive: bool, ctx: &EventContext) -> Option<Cmd> {
        let pending = &self.0;
        if !ctx.line().is_empty() || pending.dismissed.load(Ordering::Relaxed) {
            return None;
        }
        pending.dismissed.store(true, Ordering::Relaxed);
        Some(Cmd::Insert(1, pending.text.clone()))
    }
}

/// Completion of slash commands and file paths, the styled prompt, a
/// suggested message and the status lines under the input.
#[derive(Default)]
struct ChatHelper {
    files: FilenameCompleter,
    commands: SlashCommands,
    prompt: String,
    block: Option<Arc<StatusBlock>>,
    pending: Option<Arc<Pending>>,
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
        let commands: Vec<Pair> = self
            .commands
            .completing(&line[..pos])
            .into_iter()
            .map(|command| Pair {
                display: command.name.clone(),
                replacement: command.name.clone(),
            })
            .collect();
        if !commands.is_empty() {
            return Ok((0, commands));
        }
        self.files.complete(line, pos, ctx)
    }
}

impl Hinter for ChatHelper {
    type Hint = StatusHint;

    fn hint(&self, line: &str, _pos: usize, _ctx: &rustyline::Context<'_>) -> Option<StatusHint> {
        let placeholder = self.pending.as_ref().and_then(|pending| pending.placeholder(line));
        let status = self.block.as_ref().and_then(|block| block.hint());
        match (placeholder, status) {
            (None, None) => None,
            (placeholder, status) => Some(StatusHint(format!(
                "{}{}",
                placeholder.unwrap_or_default(),
                status.unwrap_or_default()
            ))),
        }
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
    fn a_line_shown_as_sent_keeps_its_lines_and_no_controls() {
        assert_eq!(
            without_controls("- fix\x1b[2J it\x07\r\n- and\u{9b}that"),
            "- fix[2J it\n- andthat"
        );
    }

    #[test]
    fn prompts_lose_their_escapes_for_width() {
        assert_eq!(visible("\x1b[1m›\x1b[0m "), "› ");
        assert_eq!(visible("> "), "> ");
    }

    #[test]
    fn a_suggestion_shows_until_the_user_types() {
        let painter = Painter::new(OutputStyle {
            color: false,
            terminal: true,
            unicode: true,
        });
        let pending = Pending {
            shown: painter.suggestion("add a retry hook", "tab"),
            text: "add a retry hook".into(),
            dismissed: AtomicBool::new(false),
        };
        assert_eq!(pending.placeholder(""), Some("add a retry hook  ⇥ tab"));
        assert_eq!(pending.placeholder("w"), None, "typing replaces it");
        assert_eq!(pending.placeholder(""), None, "and it does not come back");
        let ascii = Painter::new(OutputStyle {
            color: true,
            terminal: true,
            unicode: false,
        });
        assert_eq!(ascii.suggestion("hi", "tab"), "\x1b[2mhi\x1b[0m  \x1b[2mtab\x1b[0m");
    }

    #[test]
    fn keys_for_pickers() {
        assert_eq!(key_of(KeyCode::Char('y'), false), Some(Key::Char('y')));
        assert_eq!(key_of(KeyCode::Char('y'), true), None);
        assert_eq!(key_of(KeyCode::Char('j'), true), Some(Key::Enter));
        assert_eq!(key_of(KeyCode::Tab, false), Some(Key::Tab));
        assert_eq!(key_of(KeyCode::Down, false), Some(Key::Down));
        assert_eq!(key_of(KeyCode::Backspace, false), Some(Key::Named(NamedKey::Backspace)));
        assert_eq!(key_of(KeyCode::F(5), false), Some(Key::Named(NamedKey::F(5))));
        assert_eq!(key_of(KeyCode::F(13), false), None);
        assert_eq!(key_of(KeyCode::PageUp, false), Some(Key::Named(NamedKey::PageUp)));
    }

    #[test]
    fn slash_commands_complete_from_the_input_hooks() {
        let helper = ChatHelper {
            commands: [("/help", "list these commands"), ("/quit", "end the chat")]
                .into_iter()
                .map(|(name, summary)| aw_command::SlashCommand {
                    name: name.into(),
                    summary: summary.into(),
                })
                .collect(),
            ..ChatHelper::default()
        };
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

    fn commands() -> SlashCommands {
        [("/help", "list these commands"), ("/quit", "end the chat")]
            .into_iter()
            .map(|(name, summary)| aw_command::SlashCommand {
                name: name.into(),
                summary: summary.into(),
            })
            .collect()
    }

    #[test]
    fn a_queued_slash_command_shows_its_input_hooks_summary() {
        let lines = [
            "run the tests again",
            "/quit",
            "  /help now",
            "/quitting",
            "/unknown x",
            "a /quit",
        ]
        .map(String::from)
        .to_vec();
        let queued = queued_lines(lines, &commands());
        let summaries: Vec<Option<&str>> = queued.iter().map(|line| line.summary.as_deref()).collect();
        assert_eq!(
            summaries,
            [
                None,
                Some("end the chat"),
                Some("list these commands"),
                None,
                None,
                None
            ],
            "only a command the input hook declares has one"
        );
        assert_eq!(
            queued_lines(vec!["/quit".into()], &SlashCommands::default())[0].summary,
            None,
            "the console has no summaries of its own"
        );
    }

    #[test]
    fn initial_text_reaches_the_prompt_in_place_of_a_suggestion() {
        assert_eq!(
            starting(LineStart::Text("half typed\nqueued".into())),
            (None, "half typed\nqueued".to_string())
        );
        let (suggestion, initial) = starting(LineStart::Suggested(aw_command::Suggestion::new("add a hook")));
        assert_eq!(
            suggestion.map(|suggestion| suggestion.text).as_deref(),
            Some("add a hook")
        );
        assert_eq!(initial, "");
        assert_eq!(starting(LineStart::Empty), (None, String::new()));
    }
}
