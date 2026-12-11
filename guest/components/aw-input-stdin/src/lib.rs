//! The default input hook: each user message is a line the host's line
//! editor reads, or the prompt of a one-shot run.

use aw::prelude::*;
use aw::terminal::{self, TerminalError};
use serde::Deserialize;

/// The input hook. It takes no config.
#[derive(Deserialize)]
struct Stdin;

#[aw::hook]
impl Input for Stdin {
    async fn next(&self) -> aw::Result<Option<Message>> {
        let info = terminal::info();
        let marker = if info.unicode { "›" } else { ">" };
        let prompt = if info.output.color {
            format!("\x1b[1m{marker}\x1b[0m ")
        } else {
            format!("{marker} ")
        };
        loop {
            match terminal::read_line(&prompt).await {
                Ok(Some(text)) if text.trim().is_empty() => {}
                Ok(Some(text)) => return Ok(Some(Message::user(text))),
                Ok(None) => return Ok(None),
                Err(TerminalError::Interrupted) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}
