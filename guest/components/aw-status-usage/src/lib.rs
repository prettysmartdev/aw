//! A status line with the provider and model of the latest answer, kept
//! under the chat input, and, when `show_usage` is on, the session's
//! tokens, cache and cost and how full the context is.
//!
//! ```text
//! anthropic · claude-fable-5-2
//! anthropic · claude-fable-5-2 · 41.2k in / 5.2k out · cache 2.9k · $0.06 · ctx 18%
//! ```
//!
//! It is not one of aw's default hooks: add it to a manifest to see it.
//! `/show-usage` switches the usage on and off for the session.
//!
//! It is output middleware and only observes: it passes every completion
//! and event on unchanged. Each completion's `usage` is added to the totals
//! of its `(provider, model)`, kept in the hook's state so they survive the
//! instance being re-created, and the line is drawn again after each
//! completion and at the end of each turn. The context window and prices
//! come from the hook's config, then from the model stack's `models()`,
//! asked once a session. `/usage` shows the totals per model and the
//! context fill, and `fields` changes at run time with
//! `/set usage.fields ["tokens", "cost"]`.
//!
//! ```toml
//! [[hook]]
//! name = "usage"
//! kind = "output"
//! source = "aw:status-usage@0.1"
//! config = { show_usage = true, turn_summary = true, prices = { "claude-fable-5-2" = { input = 3, output = 15 } } }
//! permissions = { status = 1, terminal = true }
//! ```

mod catalog;
mod format;
mod totals;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aw::commands::Outcome;
use aw::prelude::*;
use aw::{EventSender, State, Usage};
use serde::Deserialize;

use crate::catalog::{Catalog, Lookup, Price};
use crate::format::Field;
use crate::totals::{Completion, Cost, Totals};

/// The session's totals.
const TOTALS: State<Totals> = State::new("totals");

/// What the model stack's `models()` said, once asked.
const CATALOG: State<Catalog> = State::new("models");

/// The hook's config.
#[derive(Deserialize, aw::Settings, aw::Config)]
#[serde(deny_unknown_fields)]
struct StatusUsage {
    /// Shows the session's usage after the provider and model: tokens,
    /// cache, cost and context fill, as `fields` says.
    #[setting(runtime, command = "show-usage", default = false)]
    #[serde(default)]
    show_usage: bool,
    /// The usage fields of the status line, in order, as a JSON list.
    #[setting(runtime, json)]
    #[serde(default = "Field::defaults")]
    #[config(
        doc = "The usage fields of the status line, in order: a list of `tokens`, `cache`, `cost` and `context`.",
        default = ["tokens", "cache", "cost", "context"]
    )]
    fields: Vec<Field>,
    /// Prints a line at the end of each turn (needs the terminal).
    #[serde(default)]
    turn_summary: bool,
    /// Prints the totals per model at the end of the session (needs the
    /// terminal).
    #[serde(default)]
    session_summary: bool,
    /// Prices per model, in US dollars per million tokens, over those
    /// `models()` gives.
    #[serde(default)]
    prices: BTreeMap<String, Price>,
    /// Context windows per model, in tokens, over those `models()` gives.
    #[serde(default)]
    context_windows: BTreeMap<String, u64>,
    /// A guest path to append one JSON record per completion to (needs an
    /// `fs` grant that can write it).
    jsonl: Option<String>,
    /// The turn under way.
    #[serde(skip)]
    turn: RefCell<Turn>,
    /// Whether the host refused the status line, so it is not asked again.
    #[serde(skip)]
    status_refused: Cell<bool>,
    /// Whether appending to `jsonl` failed, so the failure is logged once.
    #[serde(skip)]
    jsonl_failed: Cell<bool>,
}

#[test]
fn config_declaration_matches_contract() {
    assert_eq!(
        aw::__private::config_json::<StatusUsage>(),
        include_str!("config.expected.json").trim_end()
    );
}

/// What the turn under way used. A turn never outlives the instance: the
/// host re-creates instances only at turn boundaries.
struct Turn {
    started: Instant,
    totals: Totals,
    tools: u64,
}

impl Default for Turn {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            totals: Totals::default(),
            tools: 0,
        }
    }
}

#[aw::hook(permissions(status = 1))]
impl Output for StatusUsage {
    async fn render(&self, events: Events, next: &Next<Self>) -> aw::Result<()> {
        let (sender, shown) = Events::channel();
        let (usage, shown) = futures::join!(watch(events, sender), next.render(shown));
        if let Some(usage) = usage {
            self.completed(&usage).await;
        }
        shown
    }

    async fn notify(&self, event: Event, next: &Next<Self>) -> aw::Result<()> {
        match &event {
            Event::TurnStart => *self.turn.borrow_mut() = Turn::default(),
            Event::Tool(ToolActivity::Started(_)) => {
                let mut turn = self.turn.borrow_mut();
                turn.tools = turn.tools.saturating_add(1);
            }
            Event::TurnEnd => self.turn_ended().await,
            Event::SessionEnd => self.session_ended().await,
            _ => {}
        }
        next.notify(event).await
    }
}

#[aw::commands]
impl StatusUsage {
    /// Shows the session's usage per model and how full the context is.
    fn usage(&self) -> aw::Result<Outcome> {
        let totals = self.totals();
        if totals.is_empty() {
            return Ok(Outcome::done("usage: nothing used yet this session"));
        }
        let catalog = Self::cached_catalog();
        let lookup = self.lookup(&catalog);
        let mut lines = format::session_summary(&totals, &lookup);
        lines.extend(format::context_summary(&totals, &lookup));
        Ok(Outcome::done(lines.join("\n")))
    }
}

/// Passes `events` on through `sender`, returning the completion's usage.
/// It reads to the end even when the next hook stops reading, so the driver
/// is never held up.
async fn watch(mut events: Events, mut sender: EventSender) -> Option<Usage> {
    let mut usage = None;
    let mut open = true;
    while let Some(event) = events.next().await {
        if let ModelEvent::Usage(reported) = &event {
            usage = Some(reported.clone());
        }
        if open && sender.send(event).await.is_err() {
            open = false;
        }
    }
    usage
}

impl StatusUsage {
    fn lookup<'a>(&'a self, catalog: &'a Catalog) -> Lookup<'a> {
        Lookup {
            prices: &self.prices,
            context_windows: &self.context_windows,
            catalog,
        }
    }

    /// Adds a completion's usage to the totals and redraws the line.
    async fn completed(&self, usage: &Usage) {
        let completion = Completion::from(usage);
        let catalog = self.catalog().await;
        let mut totals = self.totals();
        totals.add(&completion);
        if let Err(error) = TOTALS.set(&totals) {
            aw::log!(warn, "could not keep the usage totals: {error}");
        }
        self.turn.borrow_mut().totals.add(&completion);
        self.append(&completion, &totals, &catalog);
        self.draw(&totals, &catalog);
    }

    /// The session's totals so far.
    fn totals(&self) -> Totals {
        TOTALS
            .get()
            .unwrap_or_else(|error| {
                aw::log!(warn, "could not read the usage totals: {error}");
                None
            })
            .unwrap_or_default()
    }

    /// What `models()` said of the models, asked the first time only.
    async fn catalog(&self) -> Catalog {
        if let Ok(Some(catalog)) = CATALOG.get() {
            return catalog;
        }
        let catalog = match aw::model::models().await {
            Ok(models) => Catalog::from_models(models),
            Err(error) => {
                aw::log!(debug, "no context windows or prices from the model stack: {error}");
                Catalog::default()
            }
        };
        if let Err(error) = CATALOG.set(&catalog) {
            aw::log!(warn, "could not keep the model list: {error}");
        }
        catalog
    }

    /// The catalog as it was last asked, without asking.
    fn cached_catalog() -> Catalog {
        CATALOG.get().ok().flatten().unwrap_or_default()
    }

    /// Draws the status line, unless the host refused it before.
    fn draw(&self, totals: &Totals, catalog: &Catalog) {
        if self.status_refused.get() {
            return;
        }
        let Some(line) = format::status_line(&self.fields, self.show_usage, totals, &self.lookup(catalog)) else {
            return;
        };
        if let Err(error) = aw::status::set(&[line]) {
            self.status_refused.set(true);
            aw::log!(debug, "the status line was refused: {error}");
        }
    }

    async fn turn_ended(&self) {
        let totals = self.totals();
        let catalog = Self::cached_catalog();
        self.draw(&totals, &catalog);
        if !self.turn_summary {
            return;
        }
        let line = {
            let turn = self.turn.borrow();
            if turn.totals.is_empty() {
                return;
            }
            let lookup = self.lookup(&catalog);
            let context = format::context(&totals, &lookup);
            format::turn_summary(&turn.totals, turn.tools, turn.started.elapsed(), context, &lookup)
        };
        print(&[line]).await;
    }

    async fn session_ended(&self) {
        if !self.session_summary {
            return;
        }
        let totals = self.totals();
        if totals.is_empty() {
            return;
        }
        let catalog = Self::cached_catalog();
        print(&format::session_summary(&totals, &self.lookup(&catalog))).await;
    }

    /// Appends one JSON record of `completion` to the `jsonl` file.
    fn append(&self, completion: &Completion, totals: &Totals, catalog: &Catalog) {
        let Some(path) = &self.jsonl else {
            return;
        };
        let lookup = self.lookup(catalog);
        let pricing = lookup.pricing(completion.model.as_deref());
        let estimate = match (completion.cost_usd, pricing) {
            (None, Some(pricing)) => Some(completion.tokens.estimate(&pricing)),
            _ => None,
        };
        let record = serde_json::json!({
            "time_ms": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_millis(),
            "provider": completion.provider,
            "model": completion.model,
            "input_tokens": completion.tokens.input,
            "output_tokens": completion.tokens.output,
            "cache_read_tokens": completion.tokens.cache_read,
            "cache_write_tokens": completion.tokens.cache_write,
            "reasoning_tokens": completion.tokens.reasoning,
            "cost_usd": completion.cost_usd,
            "estimated_cost_usd": estimate,
            "context_tokens": completion.tokens.context(),
            "context_window": lookup.context_window(completion.model.as_deref()),
            "session_cost_usd": match totals.cost(|model| lookup.pricing(model)) {
                Cost::Reported(cost) | Cost::Estimated(cost) => Some(cost),
                Cost::Unknown => None,
            },
        });
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{record}"));
        if let Err(error) = written
            && !self.jsonl_failed.replace(true)
        {
            aw::log!(warn, "could not append usage to {path}: {error}; grant it with `fs`");
        }
    }
}

/// Prints `lines` dim on standard error. Without the terminal grant the
/// host refuses and tells the user once.
async fn print(lines: &[String]) {
    let style = aw::terminal::Style::from(aw::terminal::info().status);
    let text: String = lines.iter().map(|line| format!("{}\n", style.dim(line))).collect();
    if let Err(error) = aw::terminal::write_status(&text).await {
        aw::log!(debug, "the usage summary was not printed: {error}");
    }
}
