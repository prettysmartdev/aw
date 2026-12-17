//! The default output and prompt hooks: the terminal chat.
//!
//! Completions stream to stdout as light Markdown, behind a spinner until the
//! first text arrives. In a chat, each running tool has a pinned line until
//! its result arrives. Without a chat or a terminal on stderr, tool starts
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
mod ticker;

use aw::prelude::*;
use aw::terminal;
use serde::Deserialize;

use crate::style::Style;
use crate::ticker::Ticker;

/// The hooks' config.
#[derive(Deserialize, aw::Config)]
#[serde(deny_unknown_fields)]
struct Cli {
    /// Shows the model's thinking, dim, instead of only how long it took.
    #[serde(default)]
    show_thinking: bool,
    #[serde(skip)]
    ticker: Ticker,
    // Parallel calls can reach the gate together. Only the question on
    // screen may consume the user's next key.
    #[serde(skip)]
    questions: futures::lock::Mutex<()>,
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
            Event::Tool(activity) => self.ticker.show(activity, style, live).await,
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
