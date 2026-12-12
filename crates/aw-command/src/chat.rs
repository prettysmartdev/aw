//! The chat around a session: where user lines come from, what Ctrl-C does,
//! and the status lines hooks show.
//!
//! The frontend provides the raw [`Console`]; [`ChatTerminal`] decides what
//! it means and is what hooks reach through `aw:host/terminal`.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use aw_engine::{Key, StatusLine, StdioError, StreamInfo, Terminal, TerminalError, TerminalInfo, TerminalStream};
use futures::future::BoxFuture;
use tokio::sync::watch;

use crate::frontend::{Status, StatusKind};

/// How soon a second Ctrl-C must follow the first to exit.
pub const DOUBLE_PRESS: Duration = Duration::from_secs(2);

/// How many lines the line editor's history keeps.
pub const HISTORY_SIZE: usize = 1000;

/// The message suggested on the first line of the chat that follows
/// first-time setup, to show what the agent can change about itself.
pub const ONBOARDING_SUGGESTION: &str = "add a model and usage status line";

/// A message suggested for the user to send, shown in the input line as a
/// dim placeholder until they type. Tab takes it as typed text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The suggested message: one line of plain text.
    pub text: String,
    /// The key that takes it, as the hint beside it names it.
    pub key: &'static str,
}

impl Suggestion {
    /// `text`, taken with Tab.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            key: "tab",
        }
    }
}

/// One slash command an input hook declares in its `aw:metadata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// As typed, with the `/`.
    pub name: String,
    /// What it does, in one line.
    pub summary: String,
}

/// The slash commands of a session, for the line editor to complete: at
/// first those its input stack's hooks declare, head first, then every
/// command the session's registry has, as the input hook reads each line.
/// The input hook dispatches them; `read-line` returns them as typed, like
/// any other line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlashCommands(Vec<SlashCommand>);

impl SlashCommands {
    /// The commands the main input stack of `manifest` declares, from the
    /// metadata in `prepared`. A name a hook nearer the head declares wins.
    pub(crate) fn of(manifest: &aw_data::ResolvedManifest, prepared: &aw_engine::Prepared) -> Self {
        let mut commands: Vec<SlashCommand> = Vec::new();
        for hook in manifest.stack(aw_data::HookKind::Input, &aw_data::StackName::main()) {
            for declared in prepared
                .metadata(&hook.name)
                .map(|metadata| &metadata.commands)
                .into_iter()
                .flatten()
            {
                let name = format!("/{}", declared.name);
                if !commands.iter().any(|known| known.name == name) {
                    commands.push(SlashCommand {
                        name,
                        summary: declared.summary.clone(),
                    });
                }
            }
        }
        Self(commands)
    }

    /// Every command, in the order declared.
    pub fn all(&self) -> &[SlashCommand] {
        &self.0
    }

    /// The commands that complete `typed`, a word starting with `/`; none
    /// for anything else.
    pub fn completing(&self, typed: &str) -> Vec<&SlashCommand> {
        if !typed.starts_with('/') || typed.contains(char::is_whitespace) {
            return Vec::new();
        }
        self.0
            .iter()
            .filter(|command| command.name.starts_with(typed))
            .collect()
    }
}

impl From<Vec<aw_engine::CommandInfo>> for SlashCommands {
    fn from(commands: Vec<aw_engine::CommandInfo>) -> Self {
        commands
            .into_iter()
            .map(|command| SlashCommand {
                name: format!("/{}", command.name),
                summary: command.summary,
            })
            .collect()
    }
}

impl FromIterator<SlashCommand> for SlashCommands {
    fn from_iter<I: IntoIterator<Item = SlashCommand>>(commands: I) -> Self {
        Self(commands.into_iter().collect())
    }
}

/// How the console reads lines for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleSettings {
    /// The file the line editor keeps its history in; its directory exists.
    pub history: std::path::PathBuf,
    /// How many lines the history keeps.
    pub history_size: usize,
    /// The slash commands to complete.
    pub commands: SlashCommands,
    /// Stdio mode (`aw -s`): stdin and stdout are a hook's line protocol,
    /// nothing is drawn, and aw's own diagnostics go to stderr as JSON
    /// lines.
    pub stdio: bool,
}

/// The user's terminal as the frontend provides it.
pub trait Console: Send + Sync {
    /// How each stream may be decorated, and whether stdin is a terminal.
    fn info(&self) -> ConsoleInfo;

    /// Reads a line with the line editor, showing `prompt`, and `suggestion`
    /// as a placeholder in the empty line until the user types: Tab puts its
    /// text in the line, any other key replaces it. `None` at the end of
    /// input (Ctrl-D); [`TerminalError::Interrupted`] on Ctrl-C at an empty
    /// prompt.
    fn read_line(
        &self,
        prompt: String,
        suggestion: Option<Suggestion>,
    ) -> BoxFuture<'static, Result<Option<String>, TerminalError>>;

    /// Reads one keypress. [`TerminalError::Interrupted`] on Ctrl-C.
    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>>;

    /// Reads all of stdin, when it is not a terminal.
    fn read_input(&self) -> BoxFuture<'static, io::Result<String>>;

    /// Writes `text` to `stream` as it is.
    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError>;

    /// Shows a line from aw itself, such as a hint, on stderr.
    fn status(&self, status: Status);

    /// Shows `lines`, the session's status lines, in place of those shown
    /// before: under the input while a line is read, and under the last
    /// line written otherwise. None removes them.
    fn status_lines(&self, lines: Vec<StatusLine>);

    /// Completes `commands` from now on, in place of those of
    /// [`ConsoleSettings::commands`]: every slash command the session has
    /// now, given before each line is read.
    fn commands(&self, commands: SlashCommands) {
        let _ = commands;
    }

    /// Reads the next line of stdin, without its line ending, in stdio
    /// mode; `None` at the end of input. Reads are served one at a time,
    /// and a line longer than [`aw_engine::MAX_STDIO_LINE`] or not UTF-8
    /// is skipped with [`StdioError::Invalid`].
    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        Box::pin(async { Err(StdioError::Unavailable) })
    }

    /// Writes `line` and a newline to stdout in stdio mode, and flushes it.
    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        let _ = line;
        Err(StdioError::Unavailable)
    }
}

/// What a [`Console`] supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleInfo {
    /// Standard output.
    pub output: StreamInfo,
    /// Standard error.
    pub status: StreamInfo,
    /// Whether symbols may use Unicode.
    pub unicode: bool,
    /// Whether stdin is a terminal a person types at.
    pub input_terminal: bool,
}

/// Ctrl-C presses, as the frontend sees them while hooks work.
///
/// During a chat turn the first press stops the turn and a second within
/// [`DOUBLE_PRESS`] ends aw; at any other time, and in a one-shot run, the
/// first press ends aw.
#[derive(Debug, Clone)]
pub struct Interrupts(Arc<watch::Sender<Presses>>);

#[derive(Debug, Clone, Copy, Default)]
struct Presses {
    chatting: bool,
    /// Stdio mode: a press stops the input, and the turn running.
    stdio: bool,
    /// Whether the input of a stdio session was stopped.
    stopped: bool,
    turn: Option<Instant>,
    forced: bool,
    /// How many times the process was told to reload (`SIGHUP`).
    hang_ups: u64,
}

impl Default for Interrupts {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(Presses::default())))
    }
}

impl Interrupts {
    /// The user pressed Ctrl-C.
    pub fn press(&self) {
        self.0.send_modify(|presses| {
            let now = Instant::now();
            match presses.turn {
                Some(first) if presses.chatting && now.duration_since(first) <= DOUBLE_PRESS => presses.forced = true,
                _ if presses.chatting => presses.turn = Some(now),
                // A stdio session ends cleanly: the turn stops and no more
                // input is read. A second press ends aw.
                _ if presses.stdio && !presses.stopped => {
                    presses.stopped = true;
                    presses.turn = Some(now);
                }
                _ => presses.forced = true,
            }
        });
    }

    /// The process was asked to stop (`SIGTERM` on Unix): in stdio mode the
    /// session ends cleanly, as at the end of input; otherwise aw ends as
    /// on Ctrl-C.
    pub fn terminate(&self) {
        self.0.send_modify(|presses| {
            if presses.stdio && !presses.stopped {
                presses.stopped = true;
                presses.turn = Some(Instant::now());
            } else {
                presses.forced = true;
            }
        });
    }

    /// The process was told to reload its manifest (`SIGHUP` on Unix).
    pub fn hang_up(&self) {
        self.0.send_modify(|presses| presses.hang_ups += 1);
    }

    /// The reload requests from now on.
    pub(crate) fn hang_ups(&self) -> HangUps {
        let presses = self.0.subscribe();
        let seen = presses.borrow().hang_ups;
        HangUps { presses, seen }
    }

    /// Completes when Ctrl-C should end aw.
    pub fn forced(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut presses = self.0.subscribe();
        async move {
            let _ = presses.wait_for(|presses| presses.forced).await;
        }
    }

    fn chatting(&self, chatting: bool) {
        self.0.send_modify(|presses| presses.chatting = chatting);
    }

    fn stdio(&self, stdio: bool) {
        self.0.send_modify(|presses| presses.stdio = stdio);
    }

    /// Completes when a stdio session's input was stopped.
    fn stopped(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut presses = self.0.subscribe();
        async move {
            let _ = presses.wait_for(|presses| presses.stopped).await;
        }
    }

    fn new_turn(&self) {
        self.0.send_modify(|presses| presses.turn = None);
    }

    fn turn_interrupted(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut presses = self.0.subscribe();
        async move {
            let _ = presses.wait_for(|presses| presses.turn.is_some()).await;
        }
    }
}

/// Reload requests (`SIGHUP`), as [`Interrupts::hang_up`] gets them.
pub(crate) struct HangUps {
    presses: watch::Receiver<Presses>,
    seen: u64,
}

impl HangUps {
    /// Waits for the next request; false once none can come.
    pub(crate) async fn next(&mut self) -> bool {
        let seen = self.seen;
        let now = match self.presses.wait_for(|presses| presses.hang_ups != seen).await {
            Ok(presses) => presses.hang_ups,
            Err(_) => return false,
        };
        self.seen = now;
        true
    }
}

/// Where user messages come from.
#[derive(Debug)]
enum Input {
    /// The person at the terminal, line by line.
    Chat { last_interrupt: Option<Instant> },
    /// One prompt, then the end of input.
    OneShot(Option<String>),
    /// All of stdin as one prompt, read when the first message is asked for.
    Piped,
    /// Stdio mode: no terminal input; a hook reads stdin as lines.
    Stdio,
}

/// The terminal hooks see: the console, with aw's chat behaviour.
pub struct ChatTerminal {
    console: Arc<dyn Console>,
    interrupts: Interrupts,
    input: Arc<Mutex<Input>>,
    chat: bool,
    /// The message suggested for the next line read: the last one given
    /// before it, by aw itself or a hook granted `suggest`.
    suggestion: Arc<Mutex<Option<String>>>,
}

impl ChatTerminal {
    /// A terminal reading `prompt` if given, else all of stdin when it is
    /// piped, else the person at the terminal.
    pub fn new(console: Arc<dyn Console>, interrupts: Interrupts, prompt: Option<String>) -> Self {
        let input = match prompt {
            Some(prompt) => Input::OneShot(Some(prompt)),
            None if console.info().input_terminal => Input::Chat { last_interrupt: None },
            None => Input::Piped,
        };
        let chat = matches!(input, Input::Chat { .. });
        interrupts.chatting(chat);
        Self {
            console,
            interrupts,
            input: Arc::new(Mutex::new(input)),
            chat,
            suggestion: Arc::new(Mutex::new(None)),
        }
    }
}

impl ChatTerminal {
    /// The terminal of stdio mode (`aw -s`): it reads no lines or keys,
    /// writes to stderr only, and serves stdin and stdout as lines to the
    /// hook granted `stdio`.
    pub fn stdio(console: Arc<dyn Console>, interrupts: Interrupts) -> Self {
        interrupts.chatting(false);
        interrupts.stdio(true);
        Self {
            console,
            interrupts,
            input: Arc::new(Mutex::new(Input::Stdio)),
            chat: false,
            suggestion: Arc::new(Mutex::new(None)),
        }
    }

    fn is_stdio(&self) -> bool {
        matches!(*self.input.lock().unwrap_or_else(PoisonError::into_inner), Input::Stdio)
    }
}

impl Drop for ChatTerminal {
    fn drop(&mut self) {
        self.interrupts.chatting(false);
        self.interrupts.stdio(false);
    }
}

fn info_line(text: String) -> Status {
    Status {
        kind: StatusKind::Info,
        subject: None,
        text,
        detail: None,
    }
}

impl Terminal for ChatTerminal {
    fn info(&self) -> TerminalInfo {
        let info = self.console.info();
        if self.is_stdio() {
            // Writes go to stderr, plain: stdout is the protocol's.
            return TerminalInfo {
                output: info.status,
                status: info.status,
                unicode: info.unicode,
                interactive: false,
                chat: false,
                live: true,
                stdio: true,
            };
        }
        TerminalInfo {
            output: info.output,
            status: info.status,
            unicode: info.unicode,
            interactive: info.input_terminal,
            chat: self.chat,
            live: self.chat,
            stdio: false,
        }
    }

    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        self.interrupts.new_turn();
        let console = Arc::clone(&self.console);
        let input = Arc::clone(&self.input);
        // A suggestion is for this line only, taken or not.
        let mut suggestion = self
            .suggestion
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .map(Suggestion::new);
        Box::pin(async move {
            let piped = {
                let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
                match &mut *input {
                    Input::OneShot(prompt) => return Ok(prompt.take()),
                    Input::Stdio => return Ok(None),
                    Input::Piped => {
                        *input = Input::OneShot(None);
                        true
                    }
                    Input::Chat { .. } => false,
                }
            };
            if piped {
                let text = console
                    .read_input()
                    .await
                    .map_err(|error| TerminalError::Io(format!("could not read stdin: {error}")))?;
                return Ok(Some(text).filter(|text| !text.trim().is_empty()));
            }
            loop {
                let text = match console.read_line(prompt.clone(), suggestion.take()).await {
                    Ok(Some(text)) => text,
                    Ok(None) => return Ok(None),
                    Err(TerminalError::Interrupted) => {
                        let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Input::Chat { last_interrupt } = &mut *input {
                            let now = Instant::now();
                            if last_interrupt.is_some_and(|last| now.duration_since(last) <= DOUBLE_PRESS) {
                                return Ok(None);
                            }
                            *last_interrupt = Some(now);
                        }
                        console.status(info_line("Press Ctrl-C again to exit".to_string()));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                return Ok(Some(text));
            }
        })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        if !self.console.info().input_terminal || self.is_stdio() {
            return Box::pin(async { Err(TerminalError::Unavailable) });
        }
        let console = Arc::clone(&self.console);
        let interrupts = self.interrupts.clone();
        Box::pin(async move {
            let key = console.read_key().await;
            if key == Err(TerminalError::Interrupted) {
                interrupts.press();
            }
            key
        })
    }

    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError> {
        if self.is_stdio() {
            return self.console.write(TerminalStream::Status, text);
        }
        self.console.write(stream, text)
    }

    fn read_data_line(&self) -> BoxFuture<'static, Result<Option<String>, StdioError>> {
        if !self.is_stdio() {
            return Box::pin(async { Err(StdioError::Unavailable) });
        }
        let read = self.console.read_data_line();
        let stopped = self.interrupts.stopped();
        Box::pin(async move {
            // Ctrl-C or SIGTERM ends the input, also while a read waits.
            match futures::future::select(Box::pin(stopped), read).await {
                futures::future::Either::Left(((), _)) => Ok(None),
                futures::future::Either::Right((line, _)) => line,
            }
        })
    }

    fn write_data_line(&self, line: &str) -> Result<(), StdioError> {
        if !self.is_stdio() {
            return Err(StdioError::Unavailable);
        }
        self.console.write_data_line(line)
    }

    fn interrupted(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.interrupts.turn_interrupted())
    }

    fn suggest(&self, text: String) {
        if self.chat {
            *self.suggestion.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
        }
    }

    fn commands(&self, commands: Vec<aw_engine::CommandInfo>) {
        self.console.commands(commands.into());
    }

    fn status(&self, lines: Vec<StatusLine>) {
        self.console.status_lines(lines);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use futures::executor::block_on;

    use super::*;

    /// A console that replays scripted lines and records what is shown.
    #[derive(Default)]
    struct Script {
        lines: Mutex<VecDeque<Result<Option<String>, TerminalError>>>,
        stdin: Option<String>,
        shown: Mutex<Vec<String>>,
        status: Mutex<Vec<String>>,
        /// The suggestion each line was read with.
        suggested: Mutex<Vec<Option<String>>>,
    }

    impl Console for Script {
        fn info(&self) -> ConsoleInfo {
            let plain = StreamInfo {
                terminal: false,
                color: false,
                columns: None,
            };
            ConsoleInfo {
                output: plain,
                status: plain,
                unicode: false,
                input_terminal: self.stdin.is_none(),
            }
        }

        fn read_line(
            &self,
            _prompt: String,
            suggestion: Option<Suggestion>,
        ) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
            self.suggested
                .lock()
                .unwrap()
                .push(suggestion.map(|suggestion| suggestion.text));
            let next = self.lines.lock().unwrap().pop_front().unwrap_or(Ok(None));
            Box::pin(async move { next })
        }

        fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
            Box::pin(async { Err(TerminalError::Interrupted) })
        }

        fn read_input(&self) -> BoxFuture<'static, io::Result<String>> {
            let stdin = self.stdin.clone().unwrap_or_default();
            Box::pin(async move { Ok(stdin) })
        }

        fn write(&self, _stream: TerminalStream, _text: &str) -> Result<(), TerminalError> {
            Ok(())
        }

        fn status(&self, status: Status) {
            let line = [status.subject, Some(status.text)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            self.shown.lock().unwrap().push(line.join(" "));
        }

        fn status_lines(&self, lines: Vec<StatusLine>) {
            *self.status.lock().unwrap() = lines.iter().map(StatusLine::text).collect();
        }
    }

    fn chat(lines: Vec<Result<Option<String>, TerminalError>>) -> (Arc<Script>, ChatTerminal) {
        let script = Arc::new(Script {
            lines: Mutex::new(lines.into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None);
        (script, terminal)
    }

    fn line(text: &str) -> Result<Option<String>, TerminalError> {
        Ok(Some(text.to_string()))
    }

    #[test]
    fn lines_are_returned_as_typed() {
        let (script, terminal) = chat(vec![line("/help"), line("  /quit "), line("hello"), Ok(None)]);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("/help".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("  /quit ".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("hello".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert!(script.shown.lock().unwrap().is_empty());
        assert!(terminal.info().chat);
    }

    #[test]
    fn a_suggestion_is_shown_on_the_next_line_only_and_the_last_one_wins() {
        let (script, terminal) = chat(vec![line("a"), line("b"), line("c")]);
        terminal.suggest("first".into());
        terminal.suggest("second".into());
        block_on(terminal.read_line("> ".into())).unwrap();
        block_on(terminal.read_line("> ".into())).unwrap();
        terminal.suggest("third".into());
        block_on(terminal.read_line("> ".into())).unwrap();
        assert_eq!(
            script.suggested.lock().unwrap().as_slice(),
            [Some("second".to_string()), None, Some("third".to_string())]
        );
    }

    #[test]
    fn nothing_is_suggested_without_a_chat() {
        let script = Arc::new(Script::default());
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), Some("hi".into()));
        terminal.suggest("ignored".into());
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("hi".into())));
        assert!(script.suggested.lock().unwrap().is_empty());
        assert!(terminal.suggestion.lock().unwrap().is_none());
    }

    #[test]
    fn status_lines_reach_the_console() {
        let (script, terminal) = chat(vec![]);
        let line = |text: &str| StatusLine {
            spans: vec![aw_engine::StatusSpan {
                text: text.into(),
                color: aw_engine::StatusColor::Muted,
                bold: false,
            }],
        };
        terminal.status(vec![line("41k in"), line("2 threads")]);
        assert_eq!(script.status.lock().unwrap().as_slice(), ["41k in", "2 threads"]);
        terminal.status(Vec::new());
        assert!(script.status.lock().unwrap().is_empty());
    }

    #[test]
    fn paths_are_not_commands() {
        let (_, terminal) = chat(vec![line("/etc/hosts: what is it?")]);
        assert_eq!(
            block_on(terminal.read_line("> ".into())),
            Ok(Some("/etc/hosts: what is it?".into()))
        );
    }

    #[test]
    fn a_second_ctrl_c_at_the_prompt_exits() {
        let (script, terminal) = chat(vec![Err(TerminalError::Interrupted), Err(TerminalError::Interrupted)]);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert_eq!(script.shown.lock().unwrap().as_slice(), ["Press Ctrl-C again to exit"]);
    }

    #[test]
    fn one_shot_prompts_are_read_once() {
        let script = Arc::new(Script::default());
        let terminal = ChatTerminal::new(script, Interrupts::default(), Some("hi".into()));
        assert_eq!(block_on(terminal.read_line(String::new())), Ok(Some("hi".into())));
        assert_eq!(block_on(terminal.read_line(String::new())), Ok(None));
        assert!(!terminal.info().chat);
    }

    #[test]
    fn piped_stdin_is_the_prompt() {
        let script = Arc::new(Script {
            stdin: Some("from a pipe\n".into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None);
        assert_eq!(
            block_on(terminal.read_line(String::new())),
            Ok(Some("from a pipe\n".into()))
        );
        assert!(!terminal.info().interactive);
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Unavailable));

        assert_eq!(block_on(terminal.read_line(String::new())), Ok(None));

        let empty = Arc::new(Script {
            stdin: Some(" \n".into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(empty, Interrupts::default(), None);
        assert_eq!(
            block_on(terminal.read_line(String::new())),
            Ok(None),
            "empty input ends the session"
        );
    }

    #[test]
    fn ctrl_c_stops_a_turn_then_exits() {
        let interrupts = Interrupts::default();
        interrupts.press();
        block_on(interrupts.forced());

        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::new(Arc::new(Script::default()), interrupts.clone(), None);
        interrupts.press();
        block_on(terminal.interrupted());
        let forced = interrupts.0.subscribe();
        assert!(!forced.borrow().forced);
        interrupts.press();
        block_on(interrupts.forced());

        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::new(Arc::new(Script::default()), interrupts.clone(), None);
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Interrupted));
        block_on(terminal.interrupted());
        drop(block_on(terminal.read_line(String::new())));
        assert!(interrupts.0.borrow().turn.is_none(), "a new turn starts clean");
    }

    #[test]
    fn stdio_mode_is_live_without_a_chat_and_stops_cleanly() {
        use futures::FutureExt;
        let script = Arc::new(Script::default());
        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::stdio(script.clone(), interrupts.clone());
        let info = terminal.info();
        assert!(info.live && info.stdio && !info.chat && !info.interactive);
        assert_eq!(info.output, script.info().status);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Unavailable));
        // The console reads stdin until the session is stopped.
        assert_eq!(block_on(terminal.read_data_line()), Err(StdioError::Unavailable));
        interrupts.terminate();
        assert_eq!(block_on(terminal.read_data_line()), Ok(None));
        assert!(interrupts.forced().now_or_never().is_none());
        // A second stop ends aw.
        interrupts.press();
        assert!(interrupts.forced().now_or_never().is_some());
    }
}
