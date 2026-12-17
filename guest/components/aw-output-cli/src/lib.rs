//! The default output and prompt hooks: the terminal chat.
//!
//! Completions stream to stdout as light Markdown, behind a spinner until the
//! first text arrives; thinking is summarised; tool calls show a live tail;
//! errors are shown inline. Questions are answered with one keypress. When
//! stdout is not a terminal, only the final text of each turn is written to
//! it, and tool activity goes to stderr as plain lines.
//!
//! The component exports both kinds, so one manifest entry joins the output
//! and prompt stacks as one instance.

mod activity;
mod markdown;
mod render;
mod style;
mod tail;

use std::cell::RefCell;

use aw::prelude::*;
use aw::terminal::{self, Key, TerminalError};
use serde::Deserialize;
use serde::de::{self, Deserializer};

use crate::activity::Ticker;
use crate::style::{CLEAR_LINE, Style};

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
    /// The spinner of the tool call that is running.
    #[serde(skip)]
    ticker: RefCell<Option<Ticker>>,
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
        let style = Style {
            color: info.status.color,
            unicode: info.unicode,
        };
        match event {
            Event::Tool(activity) => self.show_tool(&info, style, activity).await,
            Event::Error(error) => {
                self.stop_ticker()?;
                render::show_error(info.chat, style, &error).await
            }
            Event::TurnEnd | Event::SessionEnd => self.stop_ticker(),
            _ => Ok(()),
        }
    }
}

impl Cli {
    fn stop_ticker(&self) -> aw::Result<()> {
        if self.ticker.borrow_mut().take().is_some() {
            terminal::set_live(&[])?;
        }
        Ok(())
    }

    /// Shows what happened to a tool call: a spinner while it runs, then
    /// one line with how it ended.
    async fn show_tool(&self, info: &terminal::Info, style: Style, activity: ToolActivity) -> aw::Result<()> {
        let live = info.chat && info.output.terminal && info.status.terminal;
        match activity {
            ToolActivity::Started(call) if live => {
                self.stop_ticker()?;
                *self.ticker.borrow_mut() = Some(Ticker::start(style, &call, self.live_lines));
            }
            ToolActivity::Progress(update) if live => {
                if let Some(ticker) = self.ticker.borrow().as_ref() {
                    ticker.progress(style, update)?;
                }
            }
            activity @ (ToolActivity::Finished(_) | ToolActivity::Refused(_)) => {
                self.ticker.borrow_mut().take();
                activity::draw_ended(
                    &activity,
                    info.status.terminal.then_some(style),
                    info.status.columns.map(usize::from),
                    live,
                    terminal::set_live,
                    terminal::write_status,
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[aw::hook(permissions(terminal))]
impl Prompt for Cli {
    async fn ask(&self, question: Question) -> aw::Result<String> {
        let info = terminal::info();
        let style = Style {
            color: info.status.color,
            unicode: info.unicode,
        };
        // A gate may ask about the call we are showing. The question takes
        // its place until the pause guard drops.
        let paused = self.ticker.borrow().as_ref().and_then(Ticker::pause);
        if paused.is_some() {
            terminal::set_live(&[])?;
            terminal::write_status(CLEAR_LINE).await?;
        }
        if is_picker(&question) {
            return pick(style, info.interactive, &question).await;
        }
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
                Ok(_) => None,
                Err(error) => return Err(error.into()),
            };
            if let Some(choice) = chosen {
                terminal::write_status(&format!(" {}\n", style.dim(&choice.label))).await?;
                return Ok(choice.key.clone());
            }
        }
    }
}

/// Whether the question needs a picker: its answers are not single keys,
/// such as a list of models.
fn is_picker(question: &Question) -> bool {
    question.choices.iter().any(|choice| choice.key.chars().count() != 1)
}

/// Asks with a picker on one line: the arrows and Tab move between the
/// answers, Enter takes one and Escape takes none. It starts on the
/// default, which is the current value when a setting is picked.
async fn pick(style: Style, interactive: bool, question: &Question) -> aw::Result<String> {
    let start = question
        .default_key
        .as_ref()
        .and_then(|key| question.choices.iter().position(|choice| &choice.key == key))
        .unwrap_or(0);
    if !interactive || question.choices.is_empty() {
        return question
            .choices
            .get(start)
            .map(|choice| choice.key.clone())
            .ok_or(aw::Error::Unsupported);
    }
    let mut at = start;
    loop {
        terminal::write_status(&picker_line(style, question, at)).await?;
        let count = question.choices.len();
        match terminal::read_key().await {
            Ok(Key::Down | Key::Right | Key::Tab) => at = (at + 1) % count,
            Ok(Key::Up | Key::Left) => at = (at + count - 1) % count,
            Ok(key) if key.is_named("back-tab") => at = (at + count - 1) % count,
            Ok(Key::Enter) => {
                let choice = &question.choices[at];
                terminal::write_status(&format!(
                    "\r\x1b[2K{} {}  {}\n",
                    style.bold(&style.cyan("?")),
                    question.text,
                    style.dim(&choice.label)
                ))
                .await?;
                return Ok(choice.key.clone());
            }
            Ok(Key::Escape) | Err(TerminalError::Interrupted) => {
                terminal::write_status(&format!(
                    "\r\x1b[2K{} {}  {}\n",
                    style.bold(&style.cyan("?")),
                    question.text,
                    style.dim("cancelled")
                ))
                .await?;
                return Err(aw::Error::InvalidInput("nothing was chosen".to_string()));
            }
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// `? <question>  ‹ label ›  2/5  ↑↓ enter`, redrawn in place.
fn picker_line(style: Style, question: &Question, at: usize) -> String {
    let choice = &question.choices[at];
    let (left, right, keys) = if style.unicode {
        ("‹", "›", "↑↓ enter")
    } else {
        ("<", ">", "up/down enter")
    };
    format!(
        "\r\x1b[2K{} {}  {} {} {}  {}",
        style.bold(&style.cyan("?")),
        question.text,
        style.dim(left),
        style.bold(&choice.label),
        style.dim(right),
        style.dim(&format!("{}/{}  {keys}", at + 1, question.choices.len()))
    )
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

    #[test]
    fn many_word_answers_get_a_picker() {
        let models = Question::new("The model to use")
            .choice("claude-opus-5-5", "Claude Opus 5.5 (current)")
            .choice("claude-sonnet-5-5", "Claude Sonnet 5.5")
            .default_choice("claude-opus-5-5");
        assert!(is_picker(&models));
        assert!(!is_picker(&Question::new("Allow?").choice("y", "yes")));
        let plain = Style {
            color: false,
            unicode: false,
        };
        assert_eq!(
            picker_line(plain, &models, 1),
            "\r\x1b[2K? The model to use  < Claude Sonnet 5.5 >  2/2  up/down enter"
        );
    }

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
