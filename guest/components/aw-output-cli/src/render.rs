//! Rendering one completion as it streams.

use std::time::{Duration, Instant};

use aw::output::Assembler;
use aw::prelude::*;
use aw::terminal::{self, Info};
use futures::channel::mpsc;
use futures::{FutureExt, SinkExt, StreamExt, pin_mut, select_biased};

use crate::markdown::Markdown;
use crate::style::{CLEAR_LINE, Style, error_line};

/// How often the spinner moves.
const TICK: Duration = Duration::from_millis(100);

/// Renders `events` and returns the message they make. Stops early, keeping
/// what arrived and dropping tool calls, when the user interrupts the turn.
pub async fn render(events: Events, show_thinking: bool) -> aw::Result<Rendered> {
    let mut view = View::new(&terminal::info(), show_thinking);
    let mut message = Assembler::default();
    let (sender, mut received) = mpsc::channel(16);
    aw::spawn(pump(events, sender));
    let interrupted = terminal::interrupted().fuse();
    pin_mut!(interrupted);
    view.tick().await?;
    loop {
        let tick = aw::sleep(TICK).fuse();
        pin_mut!(tick);
        select_biased! {
            () = interrupted => {
                view.interrupted().await?;
                return Ok(message.interrupted());
            }
            event = received.next() => {
                let Some(event) = event else { break };
                view.show(&event).await?;
                if let Err(error) = message.push(event) {
                    view.failed(&error).await?;
                    return Err(error);
                }
                view.tick().await?;
            }
            () = tick => view.tick().await?,
        }
    }
    let rendered = message.finish();
    view.finish(&rendered).await?;
    Ok(rendered)
}

/// Moves events into a channel, which can be polled again after a select
/// picked another branch. Stops when the renderer has gone.
async fn pump(mut events: Events, mut sender: mpsc::Sender<ModelEvent>) {
    while let Some(event) = events.next().await {
        if sender.send(event).await.is_err() {
            return;
        }
    }
}

/// What the user sees of the completion so far.
struct View {
    status: Style,
    /// Whether stderr is a terminal, so the spinner can redraw.
    live: bool,
    /// Whether stdout is a terminal, so text streams as Markdown; otherwise
    /// only the final text is written.
    styled: bool,
    chat: bool,
    show_thinking: bool,
    markdown: Markdown,
    started: Instant,
    spinning: bool,
    ticks: usize,
    drawn: Option<Instant>,
    thinking: Option<Instant>,
    showing_thinking: bool,
    plain_text: String,
}

impl View {
    fn new(info: &Info, show_thinking: bool) -> Self {
        let output = Style {
            color: info.output.color,
            unicode: info.unicode,
        };
        Self {
            status: Style {
                color: info.status.color,
                unicode: info.unicode,
            },
            live: info.status.terminal,
            styled: info.output.terminal,
            chat: info.chat,
            show_thinking,
            markdown: Markdown::new(output, info.output.columns.map(usize::from)),
            started: Instant::now(),
            spinning: info.status.terminal,
            ticks: 0,
            drawn: None,
            thinking: None,
            showing_thinking: false,
            plain_text: String::new(),
        }
    }

    async fn show(&mut self, event: &ModelEvent) -> aw::Result<()> {
        match event {
            ModelEvent::TextDelta(delta) => {
                self.end_thinking().await?;
                if self.styled {
                    let text = self.markdown.push(delta);
                    if !text.is_empty() {
                        self.stop_spinner().await?;
                        terminal::write(&text).await?;
                    }
                } else {
                    self.stop_spinner().await?;
                    self.plain_text.push_str(delta);
                }
            }
            ModelEvent::ThinkingDelta(delta) => {
                self.thinking.get_or_insert_with(Instant::now);
                if self.show_thinking && self.live {
                    self.stop_spinner().await?;
                    self.showing_thinking = true;
                    terminal::write_status(&self.status.dim(delta)).await?;
                }
            }
            ModelEvent::ToolCall(_) => {
                self.end_thinking().await?;
                self.stop_spinner().await?;
            }
            ModelEvent::ThinkingSignature(_)
            | ModelEvent::RedactedThinking(_)
            | ModelEvent::Custom(_)
            | ModelEvent::Usage(_)
            | ModelEvent::Stop(_)
            | ModelEvent::Error(_) => {}
        }
        Ok(())
    }

    /// Redraws the spinner if it is due.
    async fn tick(&mut self) -> aw::Result<()> {
        if !self.spinning || self.drawn.is_some_and(|drawn| drawn.elapsed() < TICK) {
            return Ok(());
        }
        let frame = self.status.spinner(self.ticks);
        let elapsed = self.started.elapsed().as_secs();
        self.ticks += 1;
        self.drawn = Some(Instant::now());
        terminal::write_status(&format!(
            "{CLEAR_LINE}{}",
            self.status.dim(&format!("{frame} thinking {elapsed}s"))
        ))
        .await?;
        Ok(())
    }

    async fn stop_spinner(&mut self) -> aw::Result<()> {
        if std::mem::take(&mut self.spinning) && self.drawn.is_some() {
            terminal::write_status(CLEAR_LINE).await?;
        }
        Ok(())
    }

    /// Ends shown thinking with a newline, or summarises hidden thinking as
    /// `thought for 6s`.
    async fn end_thinking(&mut self) -> aw::Result<()> {
        let Some(since) = self.thinking.take() else {
            return Ok(());
        };
        if std::mem::take(&mut self.showing_thinking) {
            terminal::write_status("\n").await?;
        } else if self.live {
            self.stop_spinner().await?;
            let summary = format!("thought for {}s", since.elapsed().as_secs().max(1));
            terminal::write_status(&format!("{}\n", self.status.dim(&summary))).await?;
        }
        Ok(())
    }

    /// Ends the text, so whatever comes next starts on its own line.
    async fn end_text(&mut self) -> aw::Result<()> {
        self.stop_spinner().await?;
        self.end_thinking().await?;
        if self.styled {
            let rest = self.markdown.finish();
            if !rest.is_empty() {
                terminal::write(&rest).await?;
            }
        }
        Ok(())
    }

    async fn finish(&mut self, rendered: &Rendered) -> aw::Result<()> {
        self.end_text().await?;
        if !self.styled && rendered.calls.is_empty() && !self.plain_text.is_empty() {
            let mut text = std::mem::take(&mut self.plain_text);
            if !text.ends_with('\n') {
                text.push('\n');
            }
            terminal::write(&text).await?;
        }
        Ok(())
    }

    /// Shows the error a completion failed with, inline in a chat. Failures
    /// aw reports itself, and errors that end a one-shot run, are left to it.
    async fn failed(&mut self, error: &aw::Error) -> aw::Result<()> {
        self.end_text().await?;
        let reported_by_aw = matches!(error, aw::Error::Failed(_) | aw::Error::Denied(_));
        if self.chat && !reported_by_aw {
            terminal::write_status(&error_line(self.status, &error.to_string())).await?;
        }
        Ok(())
    }

    async fn interrupted(&mut self) -> aw::Result<()> {
        self.end_text().await?;
        terminal::write_status(&format!("{}\n", self.status.dim("interrupted"))).await?;
        Ok(())
    }
}
