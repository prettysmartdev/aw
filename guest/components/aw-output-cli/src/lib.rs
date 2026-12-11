//! The default output and prompt hooks: the terminal chat.
//!
//! Completions stream to stdout as light Markdown, behind a spinner until the
//! first text arrives; thinking is summarised; tool calls are one line each;
//! errors are shown inline. Questions are answered with one keypress. When
//! stdout is not a terminal, only the final text of each turn is written to
//! it, and tool activity goes to stderr as plain lines.

mod activity;
mod markdown;
mod render;
mod style;

use std::cell::RefCell;

use aw::prelude::*;
use aw::terminal::{self, Key, TerminalError};
use serde::Deserialize;

use crate::activity::Ticker;
use crate::style::Style;

/// The hooks' config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cli {
    /// Shows the model's thinking, dim, instead of only how long it took.
    #[serde(default)]
    show_thinking: bool,
    /// The spinner of the tool call that is running.
    #[serde(skip)]
    ticker: RefCell<Option<Ticker>>,
}

#[aw::hook]
impl Output for Cli {
    async fn render(&self, events: Events) -> aw::Result<Rendered> {
        render::render(events, self.show_thinking).await
    }

    async fn show_tool(&self, activity: ToolActivity) -> aw::Result<()> {
        let info = terminal::info();
        let style = Style {
            color: info.status.color,
            unicode: info.unicode,
        };
        let width = info.status.columns.map(usize::from);
        if let Some(ticker) = self.ticker.borrow_mut().take() {
            ticker.stop();
        }
        if !info.status.terminal {
            if let Some(line) = activity::plain(&activity) {
                terminal::write_status(&line).await?;
            }
            return Ok(());
        }
        match activity {
            ToolActivity::Started(call) => {
                let line = activity::started(style, width, &call);
                *self.ticker.borrow_mut() = Some(Ticker::start(style, line));
            }
            activity => terminal::write_status(&activity::ended(style, width, &activity)).await?,
        }
        Ok(())
    }
}

#[aw::hook]
impl Prompt for Cli {
    async fn ask(&self, question: Question) -> aw::Result<String> {
        let info = terminal::info();
        let style = Style {
            color: info.status.color,
            unicode: info.unicode,
        };
        if info.interactive {
            terminal::write_status(&question_line(style, &question)).await?;
        }
        loop {
            let chosen = match terminal::read_key().await {
                Ok(Key::Char(c)) => {
                    let pressed = c.to_lowercase().to_string();
                    question.choices.iter().find(|choice| choice.key == pressed)
                }
                Ok(Key::Enter | Key::Escape) | Err(TerminalError::Interrupted) => question
                    .default_key
                    .as_ref()
                    .and_then(|key| question.choices.iter().find(|choice| &choice.key == key)),
                Err(error) => return Err(error.into()),
            };
            if let Some(choice) = chosen {
                terminal::write_status(&format!(" {}\n", style.dim(&choice.label))).await?;
                return Ok(choice.key.clone());
            }
        }
    }
}

/// `? <question>  [y] yes  [n] no`, the default in bold.
fn question_line(style: Style, question: &Question) -> String {
    let mut line = format!("{} {}", style.bold(&style.cyan("?")), question.text);
    for choice in &question.choices {
        let label = format!("[{}] {}", choice.key, choice.label);
        let label = if question.default_key.as_ref() == Some(&choice.key) {
            style.bold(&label)
        } else {
            style.dim(&label)
        };
        line.push_str("  ");
        line.push_str(&label);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_show_their_choices() {
        let question = Question::new("Allow write_file a.txt?")
            .choice("y", "yes")
            .choice("n", "no")
            .default_choice("n");
        let plain = Style {
            color: false,
            unicode: true,
        };
        assert_eq!(
            question_line(plain, &question),
            "? Allow write_file a.txt?  [y] yes  [n] no"
        );
        let rich = Style {
            color: true,
            unicode: true,
        };
        assert!(question_line(rich, &question).contains("\x1b[1m[n] no\x1b[0m"));
    }
}
