//! Rendering one completion as it streams.

use std::time::{Duration, Instant};

use aw::prelude::*;
use aw::terminal::{self, Info};
use futures::channel::mpsc;
use futures::{FutureExt, SinkExt, StreamExt, pin_mut, select_biased};

use crate::markdown::Markdown;
use crate::style::{CLEAR_LINE, Style, error_line};

/// How often the spinner moves.
const TICK: Duration = Duration::from_millis(100);

/// Renders `events`. Stops early when the user interrupts the turn, which
/// also shows as a stream that ends without a stop or an error; without an
/// interrupt, such a stream is an answer the model cut short.
pub async fn render(events: Events, show_thinking: bool) -> aw::Result<()> {
    let mut view = View::new(&terminal::info(), show_thinking);
    let (sender, mut received) = mpsc::channel(16);
    aw::spawn(pump(events, sender));
    let interrupted = terminal::interrupted().fuse();
    pin_mut!(interrupted);
    view.tick().await?;
    loop {
        let tick = aw::sleep(TICK).fuse();
        pin_mut!(tick);
        select_biased! {
            () = interrupted => return view.interrupted().await,
            event = received.next() => {
                let Some(event) = event else { break };
                if let ModelEvent::Error(error) = &event {
                    return view.failed(error).await;
                }
                view.show(&event).await?;
                view.tick().await?;
            }
            () = tick => view.tick().await?,
        }
    }
    if view.stopped {
        return view.finish().await;
    }
    // The driver ends the stream on an interrupt, which can get here before
    // the interrupt itself. An interrupt earlier in the turn completes a new
    // wait at once.
    let earlier = terminal::interrupted().fuse();
    let tick = aw::sleep(TICK).fuse();
    pin_mut!(earlier, tick);
    select_biased! {
        () = interrupted => view.interrupted().await,
        () = earlier => view.interrupted().await,
        () = tick => view.ended_early().await,
    }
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
    /// Whether stderr is a terminal, so thinking can be shown.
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
    /// Whether the model asked for a tool call.
    called: bool,
    /// Whether the completion said why it stopped, so it was not cut short.
    stopped: bool,
}

impl View {
    fn new(info: &Info, show_thinking: bool) -> Self {
        let output = Style {
            color: info.output.color,
            unicode: info.unicode,
        };
        Self {
            status: Style::status(info),
            live: info.status.terminal,
            styled: info.output.terminal,
            chat: info.chat,
            show_thinking,
            markdown: Markdown::new(output, info.output.columns.map(usize::from)),
            started: Instant::now(),
            spinning: info.chat && info.status.terminal,
            ticks: 0,
            drawn: None,
            thinking: None,
            showing_thinking: false,
            plain_text: String::new(),
            called: false,
            stopped: false,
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
                self.called = true;
                self.end_thinking().await?;
                self.stop_spinner().await?;
            }
            ModelEvent::Stop(_) => self.stopped = true,
            _ => {}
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

    async fn finish(&mut self) -> aw::Result<()> {
        self.end_text().await?;
        if !self.styled && !self.called && !self.plain_text.is_empty() {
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
        show_error(self.chat, self.status, error).await
    }

    async fn interrupted(&mut self) -> aw::Result<()> {
        self.end_text().await?;
        terminal::write_status(&format!("{}\n", self.status.dim("interrupted"))).await?;
        Ok(())
    }

    /// Ends an answer the model cut short: a failure, shown as one.
    async fn ended_early(&mut self) -> aw::Result<()> {
        self.failed(&aw::Error::Unavailable("the model's answer ended early".to_string()))
            .await
    }
}

/// Shows `error`, which ended the turn, inline in a chat. Failures aw
/// reports itself, and errors that end a one-shot run, are left to it.
pub async fn show_error(chat: bool, status: Style, error: &aw::Error) -> aw::Result<()> {
    let reported_by_aw = matches!(error, aw::Error::Failed(_) | aw::Error::Denied(_));
    if chat && !reported_by_aw {
        terminal::write_status(&error_line(status, &error.to_string())).await?;
    }
    Ok(())
}
