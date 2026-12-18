//! The default output and prompt hooks: the terminal chat.
//!
//! Completions stream to stdout as light Markdown, behind a spinner until the
//! first text arrives. In a chat, each running tool has a pinned line, with
//! the last lines of its output beneath, until its result arrives. Without a chat or a terminal on stderr, tool starts
//! and results are plain lines. Approvals can expand a long argument before
//! the user answers with a keypress.
//!
//! The component exports both kinds, so one manifest entry joins the output
//! and prompt stacks as one instance.

mod activity;
mod markdown;
mod prompt;
mod render;
mod style;
mod tail;
mod ticker;

use aw::prelude::*;
use aw::terminal;
use serde::Deserialize;
use serde::de::{self, Deserializer};

use crate::style::Style;
use crate::ticker::Ticker;

/// The hooks' config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Cli {
    /// Shows the model's thinking, dim, instead of only how long it took.
    #[serde(default)]
    show_thinking: bool,
    /// How many lines of running tool output to show, from 0 (off) to 20.
    #[serde(default = "default_live_lines", deserialize_with = "read_live_lines")]
    #[config(default = 5)]
    live_lines: usize,
    #[serde(skip)]
    ticker: Ticker,
    // Parallel calls can reach the gate together. Only the question on
    // screen may consume the user's next key.
    #[serde(skip)]
    questions: futures::lock::Mutex<()>,
}

const MAX_LIVE_LINES: i64 = 20;

fn default_live_lines() -> usize {
    5
}

fn read_live_lines<'de, D: Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    let lines = i64::deserialize(deserializer)?;
    if !(0..=MAX_LIVE_LINES).contains(&lines) {
        return Err(de::Error::custom(format_args!(
            "live_lines must be between 0 and {MAX_LIVE_LINES}"
        )));
    }
    usize::try_from(lines).map_err(de::Error::custom)
}

#[aw::hook(permissions(terminal))]
impl Output for Cli {
    async fn render(&self, events: Events) -> aw::Result<()> {
        render::render(events, self.show_thinking).await
    }

    async fn notify(&self, event: Event) -> aw::Result<()> {
        let info = terminal::info();
        let style = Style::status(&info);
        let live = info.chat && info.status.terminal;
        match event {
            Event::Tool(activity) => {
                let width = info.status.columns.map(usize::from);
                self.ticker.show(activity, style, live, self.live_lines, width).await
            }
            Event::Error(error) => {
                self.ticker.clear().await?;
                render::show_error(info.chat, style, &error).await
            }
            Event::TurnEnd | Event::SessionEnd => self.ticker.clear().await,
            _ => Ok(()),
        }
    }
}

#[aw::hook(permissions(terminal))]
impl Prompt for Cli {
    async fn ask(&self, question: Question) -> aw::Result<String> {
        let _question = self.questions.lock().await;
        let info = terminal::info();
        let answer = {
            let _pause = self.ticker.pause()?;
            prompt::ask(Style::status(&info), info.interactive, &question).await
        };
        self.ticker.flush().await?;
        answer
    }
}

#[cfg(test)]
mod tests {
    use serde::de::value::{Error, MapDeserializer};

    use super::*;

    #[test]
    fn live_lines_defaults_to_five_and_checks_the_integer_range() {
        let deserialize = |lines: Option<i64>| {
            Cli::deserialize(MapDeserializer::<_, Error>::new(
                lines.into_iter().map(|lines| ("live_lines", lines)),
            ))
        };
        assert_eq!(deserialize(None).unwrap().live_lines, 5);
        for lines in [0, 20] {
            assert_eq!(deserialize(Some(lines)).unwrap().live_lines as i64, lines);
        }
        for lines in [-1, 21, i64::MAX] {
            let error = deserialize(Some(lines)).err().unwrap();
            assert_eq!(error.to_string(), "live_lines must be between 0 and 20");
        }
    }
}
