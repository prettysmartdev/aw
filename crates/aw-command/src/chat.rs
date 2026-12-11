//! The chat around a session: where user messages come from, aw's own slash
//! commands, and what Ctrl-C does.
//!
//! The frontend provides the raw [`Console`]; [`ChatTerminal`] decides what
//! it means and is what hooks reach through `aw:host/terminal`.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use aw_engine::{Key, StreamInfo, Terminal, TerminalError, TerminalInfo, TerminalStream};
use futures::future::BoxFuture;
use tokio::sync::watch;

use crate::error::AwError;
use crate::frontend::{Status, StatusKind};

/// How soon a second Ctrl-C must follow the first to exit.
pub const DOUBLE_PRESS: Duration = Duration::from_secs(2);

/// aw's own slash commands, which the line editor completes and `/help`
/// lists. Hooks never see them.
pub const SLASH_COMMANDS: &[(&str, &str)] = &[("/help", "list these commands"), ("/quit", "end the chat")];

/// The user's terminal as the frontend provides it.
pub trait Console: Send + Sync {
    /// How each stream may be decorated, and whether stdin is a terminal.
    fn info(&self) -> ConsoleInfo;

    /// Reads a line with the line editor, showing `prompt`. `None` at the end
    /// of input (Ctrl-D); [`TerminalError::Interrupted`] on Ctrl-C at an
    /// empty prompt.
    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>>;

    /// Reads one keypress. [`TerminalError::Interrupted`] on Ctrl-C.
    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>>;

    /// Reads all of stdin, when it is not a terminal.
    fn read_input(&self) -> BoxFuture<'static, io::Result<String>>;

    /// Writes `text` to `stream` as it is.
    fn write(&self, stream: TerminalStream, text: &str) -> Result<(), TerminalError>;

    /// Shows a line from aw itself, such as a hint, on stderr.
    fn status(&self, status: Status);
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
    turn: Option<Instant>,
    forced: bool,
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
                _ => presses.forced = true,
            }
        });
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

/// Where user messages come from.
#[derive(Debug)]
enum Input {
    /// The person at the terminal, line by line.
    Chat { last_interrupt: Option<Instant> },
    /// One prompt, then the end of input.
    OneShot(Option<String>),
    /// All of stdin as one prompt, read when the first message is asked for.
    Piped,
}

/// The terminal hooks see: the console, with aw's chat behaviour.
pub struct ChatTerminal {
    console: Arc<dyn Console>,
    interrupts: Interrupts,
    input: Arc<Mutex<Input>>,
    chat: bool,
}

impl ChatTerminal {
    /// A terminal reading `prompt` if given, else all of stdin when it is
    /// piped, else the person at the terminal.
    pub fn new(console: Arc<dyn Console>, interrupts: Interrupts, prompt: Option<String>) -> Result<Self, AwError> {
        let input = match prompt {
            Some(prompt) if prompt.trim().is_empty() => {
                return Err(AwError::usage("the prompt given with -p/--prompt is empty"));
            }
            Some(prompt) => Input::OneShot(Some(prompt)),
            None if console.info().input_terminal => Input::Chat { last_interrupt: None },
            None => Input::Piped,
        };
        let chat = matches!(input, Input::Chat { .. });
        interrupts.chatting(chat);
        Ok(Self {
            console,
            interrupts,
            input: Arc::new(Mutex::new(input)),
            chat,
        })
    }
}

impl Drop for ChatTerminal {
    fn drop(&mut self) {
        self.interrupts.chatting(false);
    }
}

/// What a line typed at the prompt asks for.
enum Line {
    Message(String),
    Help,
    Quit,
    Unknown(String),
}

impl Line {
    fn parse(text: String) -> Self {
        let trimmed = text.trim();
        let command = trimmed
            .strip_prefix('/')
            .filter(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()));
        match command {
            Some("help") => Line::Help,
            Some("quit") => Line::Quit,
            Some(_) => Line::Unknown(trimmed.to_string()),
            None => Line::Message(text),
        }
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
        TerminalInfo {
            output: info.output,
            status: info.status,
            unicode: info.unicode,
            interactive: info.input_terminal,
            chat: self.chat,
        }
    }

    fn read_line(&self, prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
        self.interrupts.new_turn();
        let console = Arc::clone(&self.console);
        let input = Arc::clone(&self.input);
        Box::pin(async move {
            let piped = {
                let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
                match &mut *input {
                    Input::OneShot(prompt) => return Ok(prompt.take()),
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
                let text = match console.read_line(prompt.clone()).await {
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
                match Line::parse(text) {
                    Line::Message(text) => return Ok(Some(text)),
                    Line::Quit => return Ok(None),
                    Line::Help => {
                        for (command, summary) in SLASH_COMMANDS {
                            console.status(Status {
                                kind: StatusKind::Info,
                                subject: Some((*command).to_string()),
                                text: (*summary).to_string(),
                                detail: None,
                            });
                        }
                    }
                    Line::Unknown(command) => {
                        console.status(info_line(format!(
                            "unknown command {command}; /help lists the commands"
                        )));
                    }
                }
            }
        })
    }

    fn read_key(&self) -> BoxFuture<'static, Result<Key, TerminalError>> {
        if !self.console.info().input_terminal {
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
        self.console.write(stream, text)
    }

    fn interrupted(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.interrupts.turn_interrupted())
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

        fn read_line(&self, _prompt: String) -> BoxFuture<'static, Result<Option<String>, TerminalError>> {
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
    }

    fn chat(lines: Vec<Result<Option<String>, TerminalError>>) -> (Arc<Script>, ChatTerminal) {
        let script = Arc::new(Script {
            lines: Mutex::new(lines.into()),
            ..Script::default()
        });
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None).unwrap();
        (script, terminal)
    }

    fn line(text: &str) -> Result<Option<String>, TerminalError> {
        Ok(Some(text.to_string()))
    }

    #[test]
    fn slash_commands_are_aws_own() {
        let (script, terminal) = chat(vec![line("/help"), line("/nope"), line("hello"), line("/quit")]);
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(Some("hello".into())));
        assert_eq!(block_on(terminal.read_line("> ".into())), Ok(None));
        let shown = script.shown.lock().unwrap().clone();
        assert_eq!(
            shown,
            [
                "/help list these commands",
                "/quit end the chat",
                "unknown command /nope; /help lists the commands"
            ]
        );
        assert!(terminal.info().chat);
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
        let terminal = ChatTerminal::new(script, Interrupts::default(), Some("hi".into())).unwrap();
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
        let terminal = ChatTerminal::new(script.clone(), Interrupts::default(), None).unwrap();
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
        let terminal = ChatTerminal::new(empty, Interrupts::default(), None).unwrap();
        assert_eq!(
            block_on(terminal.read_line(String::new())),
            Ok(None),
            "empty input ends the session"
        );
        assert!(ChatTerminal::new(script, Interrupts::default(), Some(" ".into())).is_err());
    }

    #[test]
    fn ctrl_c_stops_a_turn_then_exits() {
        let interrupts = Interrupts::default();
        interrupts.press();
        block_on(interrupts.forced());

        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::new(Arc::new(Script::default()), interrupts.clone(), None).unwrap();
        interrupts.press();
        block_on(terminal.interrupted());
        let forced = interrupts.0.subscribe();
        assert!(!forced.borrow().forced);
        interrupts.press();
        block_on(interrupts.forced());

        let interrupts = Interrupts::default();
        let terminal = ChatTerminal::new(Arc::new(Script::default()), interrupts.clone(), None).unwrap();
        assert_eq!(block_on(terminal.read_key()), Err(TerminalError::Interrupted));
        block_on(terminal.interrupted());
        drop(block_on(terminal.read_line(String::new())));
        assert!(interrupts.0.borrow().turn.is_none(), "a new turn starts clean");
    }
}
