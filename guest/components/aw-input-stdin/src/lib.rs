//! The default input hook: each user message is a line the host's line
//! editor reads, or the prompt of a one-shot run.
//!
//! The host returns lines as the user typed them, so this hook dispatches
//! the chat's slash commands. `/help` and `/quit` are its own: `/help`
//! lists every command the session has and `/quit` ends the input. Any
//! other `/word` goes to the session's commands, such as `/model` or
//! `/compact`; the hook shows what a command says, sends a message it
//! submits, asks a question it needs answered and runs it again with the
//! answer. A line that names no command, such as `/etc/hosts: what is
//! it?`, is a message.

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
    fn parse(text: String) -> Self {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Line::Blank;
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
            match Line::parse(text) {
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

/// Runs `line` through the session's commands and acts on the outcome,
/// asking the user and running the command again when it needs an answer.
async fn command(line: &str) -> aw::Result<Next> {
    let mut line = line.to_string();
    for _ in 0..MAX_QUESTIONS {
        let outcome = match aw::commands::run(&line).await {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return Ok(Next::Send(Message::user(line))),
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
    use super::*;

    #[test]
    fn slash_commands_are_dispatched() {
        assert_eq!(Line::parse("/help".into()), Line::Help);
        assert_eq!(Line::parse("  /quit \n".into()), Line::Quit);
        assert_eq!(Line::parse("/nope".into()), Line::Command("/nope".into()));
        assert_eq!(
            Line::parse("/model claude-sonnet-5-5\n".into()),
            Line::Command("/model claude-sonnet-5-5".into())
        );
        assert_eq!(
            Line::parse("/router:route".into()),
            Line::Command("/router:route".into())
        );
        assert_eq!(Line::parse(" \n".into()), Line::Blank);
        assert_eq!(Line::parse("hello".into()), Line::Message("hello".into()));
    }

    #[test]
    fn paths_are_messages() {
        assert_eq!(
            Line::parse("/etc/hosts: what is it?".into()),
            Line::Message("/etc/hosts: what is it?".into())
        );
        assert_eq!(Line::parse("/".into()), Line::Message("/".into()));
        assert_eq!(Line::parse("/Users/me".into()), Line::Message("/Users/me".into()));
    }

    #[test]
    fn help_lists_every_command() {
        assert_eq!(help(false, &[]), "/help  list these commands\n/quit  end the chat\n");
        assert!(help(true, &[]).starts_with("\x1b[36m/help\x1b[0m  "));
    }
}
