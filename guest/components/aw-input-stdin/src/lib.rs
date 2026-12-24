//! The default input hook: each user message is a line the host's line
//! editor reads, or the prompt of a one-shot run.
//!
//! The host returns lines as the user typed them, so this hook dispatches
//! the chat's slash commands. `/help` and `/quit` are its own: `/help`
//! lists every command the session has and `/quit` ends the input. Any
//! other `/word` goes to the session's commands, such as `/model` or
//! `/compact`; the hook shows what a command says, sends a message it
//! submits, asks a question it needs answered and runs it again with the
//! answer.
//!
//! A line that only looks like a command is a message: `/etc/hosts: what is
//! it?`, `/fix the bug` when no one offers `/fix`, and `/help me debug
//! this`, since `/help` and `/quit` stand alone. Only an unknown `/word`
//! with nothing after it is answered as a mistyped command.
//!
//! Commands are dispatched only in a chat, where a person types each line
//! at the terminal. The prompt of a one-shot run and lines read from a pipe
//! may be text nobody typed, so there every line is a message, also one
//! that starts with `/`.

use aw::commands::{CommandError, CommandInfo, Outcome};
use aw::prelude::*;
use aw::terminal::{self, Style, TerminalError};
use serde::Deserialize;

/// The input hook. It takes no config.
#[derive(Deserialize, aw::Config)]
struct Stdin;

/// The slash commands this hook answers itself, with what each does; the
/// hook's `commands(…)` declares the same to aw, for help and completion.
const COMMANDS: &[(&str, &str)] = &[("help", "list these commands"), ("quit", "end the chat")];

/// How many questions one command may ask before it gives up: a command
/// that keeps asking is broken.
const MAX_QUESTIONS: usize = 4;

/// What a line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// Nothing: a blank line.
    Blank,
    /// A message for the agent.
    Message(String),
    /// `/help`.
    Help,
    /// `/quit`.
    Quit,
    /// Another slash command, as typed and trimmed.
    Command(String),
}

impl Line {
    /// Reads a line. Only `interactive` input, typed by a person in a chat,
    /// can be a command: anything else is a message as it is.
    fn parse(text: String, interactive: bool) -> Self {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Line::Blank;
        }
        if !interactive {
            return Line::Message(text);
        }
        let word = trimmed
            .strip_prefix('/')
            .map(|rest| rest.split_whitespace().next().unwrap_or_default())
            .filter(|word| {
                word.starts_with(|c: char| c.is_ascii_lowercase())
                    && word
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | ':' | '.'))
            });
        match word {
            Some("help") if trimmed == "/help" => Line::Help,
            Some("quit") if trimmed == "/quit" => Line::Quit,
            // Followed by text, which neither takes.
            Some("help" | "quit") => Line::Message(text),
            Some(_) => Line::Command(trimmed.to_string()),
            None => Line::Message(text),
        }
    }
}

/// What to do after a command.
enum Next {
    /// Read the next line.
    Read,
    /// Send this message.
    Send(Message),
    /// End the input.
    End,
}

#[aw::hook(permissions(terminal), commands(help = "list these commands", quit = "end the chat"))]
impl Input for Stdin {
    async fn take_waiting(&self) -> aw::Result<Vec<Message>> {
        Ok(take_messages(&terminal::queued(), terminal::take_queued))
    }

    async fn waiting(&self) -> aw::Result<()> {
        wait_for_messages(terminal::queued, terminal::line_queued).await;
        Ok(())
    }

    async fn next(&self) -> aw::Result<Option<Message>> {
        let info = terminal::info();
        let marker = if info.unicode { "›" } else { ">" };
        let color = info.status.color;
        let prompt = format!("{} ", Style::from(info.output).bold(marker));
        loop {
            let text = match terminal::read_line(&prompt).await {
                Ok(Some(text)) => text,
                Ok(None) => return Ok(None),
                Err(TerminalError::Interrupted) => continue,
                Err(error) => return Err(error.into()),
            };
            match Line::parse(text, info.chat) {
                Line::Blank => {}
                Line::Message(text) => return Ok(Some(Message::user(text))),
                Line::Quit => return Ok(None),
                Line::Help => terminal::write_status(&help(color, &aw::commands::list().await)).await?,
                Line::Command(line) => match command(&line).await? {
                    Next::Read => {}
                    Next::Send(message) => return Ok(Some(message)),
                    Next::End => return Ok(None),
                },
            }
        }
    }
}

/// Take only the plain lines in this snapshot. In particular, lines added
/// between the peek and the take stay queued for a later call.
fn take_messages(queued: &[String], take: impl FnOnce(usize) -> Vec<String>) -> Vec<Message> {
    take(plain_count(queued)).into_iter().map(Message::user).collect()
}

fn plain_count(queued: &[String]) -> usize {
    queued
        .iter()
        .take_while(|line| !line.trim_start().starts_with('/'))
        .count()
}

async fn wait_for_messages<F: std::future::Future<Output = ()>>(
    queued: impl Fn() -> Vec<String>,
    line_queued: impl Fn() -> F,
) {
    loop {
        let lines = queued();
        if plain_count(&lines) > 0 {
            return;
        }
        if !lines.is_empty() {
            // A slash command can only leave through next at the boundary.
            // line-queued is already ready for a nonempty queue, so awaiting
            // it here would spin. This wait belongs to the current turn.
            std::future::pending::<()>().await;
        }
        line_queued().await;
    }
}

/// Whether anything follows the command `line` names.
fn has_text(line: &str) -> bool {
    line.split_whitespace().nth(1).is_some()
}

/// Runs `typed` through the session's commands and acts on the outcome,
/// asking the user and running the command again when it needs an answer.
/// A command no one offers is a message when the user typed text after it.
async fn command(typed: &str) -> aw::Result<Next> {
    let mut line = typed.to_string();
    for _ in 0..MAX_QUESTIONS {
        let outcome = match aw::commands::run(&line).await {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return Ok(Next::Send(Message::user(line))),
            // Only what the user typed is a message, never the answer to
            // a command's question.
            Err(CommandError::Unknown(_)) if line == typed && has_text(typed) => {
                return Ok(Next::Send(Message::user(line)));
            }
            Err(CommandError::Unknown(name)) => {
                terminal::write_status(&format!("unknown command /{name}; /help lists the commands\n")).await?;
                return Ok(Next::Read);
            }
            // aw has shown the user why.
            Err(CommandError::Failed(_)) => return Ok(Next::Read),
            Err(error) => {
                terminal::write_status(&format!("{error}\n")).await?;
                return Ok(Next::Read);
            }
        };
        match outcome {
            Outcome::Done(Some(text)) => {
                terminal::write_status(&format!("{}\n", text.trim_end())).await?;
                return Ok(Next::Read);
            }
            Outcome::Submit(message) => return Ok(Next::Send(message)),
            Outcome::Exit => return Ok(Next::End),
            Outcome::Choose(choice) => match aw::prompt::ask(choice.question).await {
                Ok(answer) => line = format!("/{} {answer}", choice.command),
                // Escape or Ctrl-C: nothing was chosen.
                Err(_) => return Ok(Next::Read),
            },
            _ => return Ok(Next::Read),
        }
    }
    terminal::write_status(&format!("{line} kept asking; nothing changed\n")).await?;
    Ok(Next::Read)
}

/// The list `/help` shows: this hook's commands, then every command the
/// session has, the names in cyan when colour is on.
fn help(color: bool, listed: &[CommandInfo]) -> String {
    let own = COMMANDS
        .iter()
        .map(|(name, summary)| (format!("/{name}"), summary.to_string()));
    let others = listed
        .iter()
        .filter(|command| !COMMANDS.iter().any(|(name, _)| *name == command.name))
        .map(|command| {
            let name = match &command.args_hint {
                Some(hint) => format!("/{} {hint}", command.name),
                None => format!("/{}", command.name),
            };
            (name, command.summary.clone())
        });
    let rows: Vec<(String, String)> = own.chain(others).collect();
    let width = rows.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0);
    rows.iter()
        .map(|(name, summary)| {
            let padding = " ".repeat(width - name.chars().count());
            format!("{}{padding}  {summary}\n", Style::new(color).cyan(name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::{Future, ready};
    use std::task::{Context, Poll, Waker};

    use super::*;

    #[test]
    fn waiting_messages_stop_at_a_slash_command() {
        let mut queue = vec!["first", "second", "  /queued next-turn", "later"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        let snapshot = queue.clone();
        let messages = take_messages(&snapshot, |count| queue.drain(..count).collect());
        assert_eq!(
            messages.iter().map(Message::text).collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert!(messages.iter().all(|message| message.role == Role::User));
        assert_eq!(queue, ["  /queued next-turn", "later"]);
        assert!(take_messages(&queue.clone(), |count| queue.drain(..count).collect()).is_empty());
        assert_eq!(queue, ["  /queued next-turn", "later"]);
    }

    #[test]
    fn an_empty_queue_has_no_waiting_messages() {
        assert!(
            take_messages(&[], |count| {
                assert_eq!(count, 0);
                Vec::new()
            })
            .is_empty()
        );
    }

    #[test]
    fn lines_added_after_the_snapshot_stay_queued() {
        let mut queue = vec!["first".to_string()];
        let snapshot = queue.clone();
        queue.push("arrived later".to_string());
        let messages = take_messages(&snapshot, |count| queue.drain(..count).collect());
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "first");
        assert_eq!(queue, ["arrived later"]);
    }

    #[test]
    fn waiting_only_completes_for_a_plain_head() {
        let mut context = Context::from_waker(Waker::noop());
        for lines in [vec![], vec!["/quit".to_string(), "later".to_string()]] {
            let mut wait = std::pin::pin!(wait_for_messages(|| lines.clone(), std::future::pending));
            assert_eq!(wait.as_mut().poll(&mut context), Poll::Pending);
        }
        let mut wait = std::pin::pin!(wait_for_messages(|| vec!["hello".to_string()], || ready(())));
        assert_eq!(wait.as_mut().poll(&mut context), Poll::Ready(()));
    }

    #[test]
    fn waiting_rechecks_the_head_after_a_line_arrives() {
        let mut context = Context::from_waker(Waker::noop());
        for (line, expected) in [("hello", Poll::Ready(())), ("/quit", Poll::Pending)] {
            let queue = RefCell::new(Vec::new());
            let mut wait = std::pin::pin!(wait_for_messages(
                || queue.borrow().clone(),
                || {
                    queue.borrow_mut().push(line.to_string());
                    ready(())
                }
            ));
            assert_eq!(wait.as_mut().poll(&mut context), expected);
        }
    }

    #[test]
    fn slash_commands_are_dispatched() {
        assert_eq!(Line::parse("/help".into(), true), Line::Help);
        assert_eq!(Line::parse("  /quit \n".into(), true), Line::Quit);
        assert_eq!(Line::parse("/nope".into(), true), Line::Command("/nope".into()));
        assert_eq!(
            Line::parse("/model claude-sonnet-5-5\n".into(), true),
            Line::Command("/model claude-sonnet-5-5".into())
        );
        assert_eq!(
            Line::parse("/router:route".into(), true),
            Line::Command("/router:route".into())
        );
        assert_eq!(Line::parse(" \n".into(), true), Line::Blank);
        assert_eq!(Line::parse("hello".into(), true), Line::Message("hello".into()));
    }

    #[test]
    fn help_and_quit_followed_by_text_are_messages() {
        for line in ["/help me debug this", "/quit smoking: a plan", "/help\nwith this"] {
            assert_eq!(Line::parse(line.into(), true), Line::Message(line.into()), "{line}");
        }
    }

    #[test]
    fn only_a_command_with_text_after_it_can_be_a_message() {
        assert!(has_text("/fix the bug"));
        assert!(has_text("/fix\n- the bug"));
        assert!(!has_text("/modle"));
    }

    #[test]
    fn paths_are_messages() {
        assert_eq!(
            Line::parse("/etc/hosts: what is it?".into(), true),
            Line::Message("/etc/hosts: what is it?".into())
        );
        assert_eq!(Line::parse("/".into(), true), Line::Message("/".into()));
        assert_eq!(Line::parse("/Users/me".into(), true), Line::Message("/Users/me".into()));
    }

    #[test]
    fn help_lists_every_command() {
        assert_eq!(help(false, &[]), "/help  list these commands\n/quit  end the chat\n");
        assert!(help(true, &[]).starts_with("\x1b[36m/help\x1b[0m  "));
    }

    #[test]
    fn input_nobody_typed_is_never_a_command() {
        for line in [
            "/help",
            "/quit",
            "/set gate.allow [\"shell\"]",
            "/deploy now",
            "  /compact\n",
        ] {
            assert_eq!(
                Line::parse(line.to_string(), false),
                Line::Message(line.to_string()),
                "{line}"
            );
            assert!(
                !matches!(Line::parse(line.to_string(), true), Line::Message(_)),
                "{line}"
            );
        }
        assert_eq!(Line::parse(" \n".into(), false), Line::Blank);
        assert_eq!(Line::parse("hello".into(), false), Line::Message("hello".into()));
    }
}
