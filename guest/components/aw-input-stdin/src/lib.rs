//! The default input hook: each user message is a line the host's line
//! editor reads, or the prompt of a one-shot run.
//!
//! The host returns lines as the user typed them, so this hook dispatches
//! the chat's slash commands: `/help` lists them and `/quit` ends the
//! input. A line that starts with `/` and a word it does not know gets a
//! hint; any other line, such as `/etc/hosts: what is it?`, is a message.

use aw::prelude::*;
use aw::terminal::{self, TerminalError};
use serde::Deserialize;

/// The input hook. It takes no config.
#[derive(Deserialize)]
struct Stdin;

/// The slash commands this hook dispatches, with what each does; the
/// hook's `commands(…)` declares the same to aw, for completion.
const COMMANDS: &[(&str, &str)] = &[("/help", "list these commands"), ("/quit", "end the chat")];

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
    /// A slash command this hook does not know.
    Unknown(String),
}

impl Line {
    fn parse(text: String) -> Self {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Line::Blank;
        }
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

#[aw::hook(permissions(terminal), commands(help = "list these commands", quit = "end the chat"))]
impl Input for Stdin {
    async fn next(&self) -> aw::Result<Option<Message>> {
        let info = terminal::info();
        let marker = if info.unicode { "›" } else { ">" };
        let color = info.status.color;
        let prompt = if info.output.color {
            format!("\x1b[1m{marker}\x1b[0m ")
        } else {
            format!("{marker} ")
        };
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
                Line::Help => terminal::write_status(&help(color)).await?,
                Line::Unknown(command) => {
                    terminal::write_status(&format!("unknown command {command}; /help lists the commands\n")).await?;
                }
            }
        }
    }
}

/// The list `/help` shows, the commands in cyan when colour is on.
fn help(color: bool) -> String {
    COMMANDS
        .iter()
        .map(|(command, summary)| {
            if color {
                format!("\x1b[36m{command}\x1b[0m  {summary}\n")
            } else {
                format!("{command}  {summary}\n")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands_are_dispatched_here() {
        assert_eq!(Line::parse("/help".into()), Line::Help);
        assert_eq!(Line::parse("  /quit \n".into()), Line::Quit);
        assert_eq!(Line::parse("/nope".into()), Line::Unknown("/nope".into()));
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
    }

    #[test]
    fn help_lists_every_command() {
        assert_eq!(help(false), "/help  list these commands\n/quit  end the chat\n");
        assert!(help(true).starts_with("\x1b[36m/help\x1b[0m  "));
    }
}
