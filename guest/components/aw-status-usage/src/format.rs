//! The status line and the printed summaries.

use std::time::Duration;

use aw::status::{Color, Line, Span};
use serde::{Deserialize, Serialize};

use crate::catalog::Lookup;
use crate::totals::{Cost, ModelTotals, Tokens, Totals, fill};

/// A usage field of the status line, shown after the provider and model
/// when `show_usage` is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, aw::ConfigShape)]
#[serde(rename_all = "kebab-case")]
pub enum Field {
    /// Input and output tokens of the session.
    Tokens,
    /// Input tokens of the session read from the cache.
    Cache,
    /// The session's cost.
    Cost,
    /// How full the last request left the context.
    Context,
}

impl Field {
    /// Every field, in the default order.
    pub fn defaults() -> Vec<Field> {
        vec![Field::Tokens, Field::Cache, Field::Cost, Field::Context]
    }
}

/// A token count: `410`, `3.2k`, `41.2k`, `123k`, `1.5M`.
pub fn count(tokens: u64) -> String {
    if tokens < 1000 {
        return tokens.to_string();
    }
    let (value, suffix) = if tokens < 999_500 {
        (tokens as f64 / 1e3, "k")
    } else {
        (tokens as f64 / 1e6, "M")
    };
    let text = if value < 99.95 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    format!("{}{suffix}", text.strip_suffix(".0").unwrap_or(&text))
}

/// A cost: `$0.06`, `$0.004`, `~$0.06` when estimated, none when unknown.
pub fn cost(cost: Cost) -> Option<String> {
    let (usd, mark) = match cost {
        Cost::Reported(usd) => (usd, ""),
        Cost::Estimated(usd) => (usd, "~"),
        Cost::Unknown => return None,
    };
    Some(if usd > 0.0 && usd < 0.001 {
        format!("{mark}<$0.001")
    } else if usd < 0.01 && usd > 0.0 {
        format!("{mark}${usd:.3}")
    } else {
        format!("{mark}${usd:.2}")
    })
}

/// A duration: `6.1s`, `2m 5s`.
pub fn duration(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("{:.1}s", elapsed.as_secs_f64())
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

fn tokens(tokens: &Tokens) -> String {
    format!("{} in / {} out", count(tokens.input), count(tokens.output))
}

/// The context fill of the most recent completion, in percent.
pub fn context(totals: &Totals, lookup: &Lookup<'_>) -> Option<u64> {
    let last = totals.last.as_ref()?;
    fill(last.context, lookup.context_window(last.model.as_deref())?)
}

/// How full the context is, as `/usage` shows it: `context: 36k of 200k
/// tokens (18%)`, or without the window when no one knows it.
pub fn context_summary(totals: &Totals, lookup: &Lookup<'_>) -> Option<String> {
    let last = totals.last.as_ref()?;
    Some(match lookup.context_window(last.model.as_deref()) {
        Some(window) => match fill(last.context, window) {
            Some(percent) => format!(
                "context: {} of {} tokens ({percent}%)",
                count(last.context),
                count(window)
            ),
            None => format!("context: {} tokens", count(last.context)),
        },
        None => format!("context: {} tokens, window unknown", count(last.context)),
    })
}

/// The status line: the provider and model of the latest completion, then,
/// when `show_usage` is on, the usage `fields`. None before anything was
/// used, or when nothing is known to show.
pub fn status_line(fields: &[Field], show_usage: bool, totals: &Totals, lookup: &Lookup<'_>) -> Option<Line> {
    let last = totals.last.as_ref()?;
    let all = totals.tokens();
    let mut spans: Vec<Span> = Vec::new();
    let named = [
        last.provider
            .as_ref()
            .map(|provider| Span::new(provider.clone()).color(Color::Muted)),
        last.model
            .as_ref()
            .map(|model| Span::new(model.clone()).color(Color::Accent).bold()),
    ];
    let usage = fields.iter().filter(|_| show_usage).map(|field| match field {
        Field::Tokens => Some(Span::new(tokens(&all))),
        Field::Cache => (all.cache_read > 0).then(|| Span::new(format!("cache {}", count(all.cache_read)))),
        Field::Cost => cost(totals.cost(|model| lookup.pricing(model))).map(Span::new),
        Field::Context => context(totals, lookup).map(|percent| {
            let color = match percent {
                95.. => Color::Error,
                80.. => Color::Warning,
                _ => Color::Muted,
            };
            Span::new(format!("ctx {percent}%")).color(color)
        }),
    });
    for span in named.into_iter().chain(usage).flatten() {
        if !spans.is_empty() {
            spans.push(Span::new(" · ").color(Color::Muted));
        }
        spans.push(span);
    }
    (!spans.is_empty()).then(|| spans.into_iter().fold(Line::new(), Line::with))
}

/// What a turn did, as one line:
/// `turn: 3.2k in / 410 out · cache 2.9k · $0.004 · 2 tools · 6.1s · ctx 18%`.
pub fn turn_summary(turn: &Totals, tools: u64, elapsed: Duration, context: Option<u64>, lookup: &Lookup<'_>) -> String {
    let all = turn.tokens();
    let mut parts = vec![tokens(&all)];
    if all.cache_read > 0 {
        parts.push(format!("cache {}", count(all.cache_read)));
    }
    parts.extend(cost(turn.cost(|model| lookup.pricing(model))));
    if tools > 0 {
        parts.push(format!("{tools} tool{}", if tools == 1 { "" } else { "s" }));
    }
    parts.push(duration(elapsed));
    parts.extend(context.map(|percent| format!("ctx {percent}%")));
    format!("turn: {}", parts.join(" · "))
}

/// The session's totals: a line per model, then one for all of them when
/// there were several.
pub fn session_summary(totals: &Totals, lookup: &Lookup<'_>) -> Vec<String> {
    let mut lines: Vec<String> = totals
        .models
        .iter()
        .map(|model| {
            let name = model_name(model);
            let cost = model.cost(lookup.pricing(model.model.as_deref()).as_ref());
            format!("usage: {name} · {}", usage(model.completions, &model.tokens, cost))
        })
        .collect();
    if totals.models.len() > 1 {
        let cost = totals.cost(|model| lookup.pricing(model));
        lines.push(format!(
            "usage: total · {}",
            usage(totals.completions(), &totals.tokens(), cost)
        ));
    }
    lines
}

/// `2 requests · 41.2k in / 5.2k out (1.1k reasoning) · cache 2.9k read / 1k written · $0.06`.
fn usage(completions: u64, all: &Tokens, total: Cost) -> String {
    let mut parts = vec![format!(
        "{completions} request{}",
        if completions == 1 { "" } else { "s" }
    )];
    let mut used = tokens(all);
    if all.reasoning > 0 {
        used.push_str(&format!(" ({} reasoning)", count(all.reasoning)));
    }
    parts.push(used);
    match (all.cache_read, all.cache_write) {
        (0, 0) => {}
        (read, 0) => parts.push(format!("cache {} read", count(read))),
        (read, written) => parts.push(format!("cache {} read / {} written", count(read), count(written))),
    }
    parts.extend(cost(total));
    parts.join(" · ")
}

/// A model's name as summaries show it: `anthropic · claude-x`.
fn model_name(model: &ModelTotals) -> String {
    let name: Vec<&str> = [model.provider.as_deref(), model.model.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    if name.is_empty() {
        "unknown model".to_string()
    } else {
        name.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aw::{Pricing, Usage};

    use super::*;
    use crate::catalog::{Catalog, Price};
    use crate::totals::Completion;

    fn text(line: &Line) -> String {
        line.spans.iter().map(|span| span.text.as_str()).collect()
    }

    fn completion(provider: &str, model: &str, usage: Usage) -> Completion {
        Completion::from(&usage.with_model(model).with_provider(provider))
    }

    struct Fixture {
        prices: BTreeMap<String, Price>,
        windows: BTreeMap<String, u64>,
        catalog: Catalog,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                prices: BTreeMap::new(),
                windows: BTreeMap::new(),
                catalog: Catalog::default(),
            }
        }

        fn lookup(&self) -> Lookup<'_> {
            Lookup {
                prices: &self.prices,
                context_windows: &self.windows,
                catalog: &self.catalog,
            }
        }
    }

    #[test]
    fn counts_take_k_and_m_suffixes() {
        let cases = [
            (0, "0"),
            (410, "410"),
            (999, "999"),
            (1000, "1k"),
            (3210, "3.2k"),
            (41_249, "41.2k"),
            (99_949, "99.9k"),
            (99_950, "100k"),
            (123_456, "123k"),
            (999_499, "999k"),
            (999_500, "1M"),
            (1_520_000, "1.5M"),
            (250_000_000, "250M"),
        ];
        for (tokens, expected) in cases {
            assert_eq!(count(tokens), expected, "{tokens}");
        }
    }

    #[test]
    fn costs_show_cents_or_tenths_of_a_cent() {
        assert_eq!(cost(Cost::Reported(0.0612)).as_deref(), Some("$0.06"));
        assert_eq!(cost(Cost::Reported(0.0041)).as_deref(), Some("$0.004"));
        assert_eq!(cost(Cost::Estimated(0.0612)).as_deref(), Some("~$0.06"));
        assert_eq!(cost(Cost::Estimated(0.0004)).as_deref(), Some("~<$0.001"));
        assert_eq!(cost(Cost::Reported(0.0)).as_deref(), Some("$0.00"));
        assert_eq!(cost(Cost::Reported(12.5)).as_deref(), Some("$12.50"));
        assert_eq!(cost(Cost::Unknown), None);
    }

    #[test]
    fn durations_are_seconds_then_minutes() {
        assert_eq!(duration(Duration::from_millis(6140)), "6.1s");
        assert_eq!(duration(Duration::from_secs(125)), "2m 5s");
    }

    #[test]
    fn the_full_line() {
        let mut fixture = Fixture::new();
        fixture.windows.insert("fable-5-2".into(), 200_000);
        fixture.prices.insert(
            "fable-5-2".into(),
            serde_json::from_str(r#"{"input":1,"output":5}"#).unwrap(),
        );
        let mut totals = Totals::default();
        totals.add(&completion(
            "anthropic",
            "fable-5-2",
            Usage::new(41_200, 5_200).with_cache(Some(2_900), Some(0)),
        ));
        totals.last.as_mut().unwrap().context = 36_000;
        let line = status_line(&Field::defaults(), true, &totals, &fixture.lookup()).unwrap();
        assert_eq!(
            text(&line),
            "anthropic · fable-5-2 · 41.2k in / 5.2k out · cache 2.9k · ~$0.07 · ctx 18%"
        );
        assert_eq!(line.spans[0].color, Color::Muted);
        assert_eq!(line.spans[2].color, Color::Accent);
        assert!(line.spans[2].bold);
        assert_eq!(line.spans.last().unwrap().color, Color::Muted);
    }

    #[test]
    fn each_field_is_left_out_when_unknown() {
        let fixture = Fixture::new();
        let mut totals = Totals::default();
        assert_eq!(status_line(&Field::defaults(), true, &totals, &fixture.lookup()), None);
        totals.add(&Completion::from(&Usage::new(12, 40)));
        let line = status_line(&Field::defaults(), true, &totals, &fixture.lookup()).unwrap();
        assert_eq!(text(&line), "12 in / 40 out");

        totals.add(&completion("openai", "gpt-x", Usage::new(12, 40).with_cost_usd(0.02)));
        let line = status_line(&Field::defaults(), true, &totals, &fixture.lookup()).unwrap();
        assert_eq!(
            text(&line),
            "openai · gpt-x · 24 in / 80 out",
            "the first completion's cost is unknown, so the session's is"
        );
        let named = status_line(&[], true, &totals, &fixture.lookup()).unwrap();
        assert_eq!(text(&named), "openai · gpt-x", "the provider and model always show");
        let reordered = status_line(&[Field::Cache, Field::Tokens], true, &totals, &fixture.lookup()).unwrap();
        assert_eq!(text(&reordered), "openai · gpt-x · 24 in / 80 out");
    }

    #[test]
    fn usage_shows_only_when_switched_on() {
        let fixture = Fixture::new();
        let mut totals = Totals::default();
        totals.add(&completion("anthropic", "fable-5-2", Usage::new(12, 40)));
        let line = status_line(&Field::defaults(), false, &totals, &fixture.lookup()).unwrap();
        assert_eq!(text(&line), "anthropic · fable-5-2");
        let line = status_line(&Field::defaults(), true, &totals, &fixture.lookup()).unwrap();
        assert_eq!(text(&line), "anthropic · fable-5-2 · 12 in / 40 out");
        let mut unnamed = Totals::default();
        unnamed.add(&Completion::from(&Usage::new(12, 40)));
        assert_eq!(
            status_line(&Field::defaults(), false, &unnamed, &fixture.lookup()),
            None,
            "nothing known to show"
        );
    }

    #[test]
    fn the_context_fill_warns_as_it_fills() {
        let mut fixture = Fixture::new();
        fixture.catalog = Catalog::from_models(vec![aw::ModelInfo::new("m").with_context_window(100)]);
        let color = |context: u64| {
            let mut totals = Totals::default();
            totals.add(&completion("p", "m", Usage::new(context, 1)));
            let line = status_line(&[Field::Context], true, &totals, &fixture.lookup()).unwrap();
            let fill = line.spans.last().unwrap();
            (fill.text.clone(), fill.color)
        };
        assert_eq!(color(79), ("ctx 79%".to_string(), Color::Muted));
        assert_eq!(color(80), ("ctx 80%".to_string(), Color::Warning));
        assert_eq!(color(95), ("ctx 95%".to_string(), Color::Error));
    }

    #[test]
    fn turn_summaries_count_tools_and_time() {
        let fixture = Fixture::new();
        let mut turn = Totals::default();
        turn.add(&completion(
            "openai",
            "m",
            Usage::new(3_200, 410)
                .with_cache(Some(2_900), None)
                .with_cost_usd(0.004),
        ));
        assert_eq!(
            turn_summary(&turn, 2, Duration::from_millis(6_100), Some(18), &fixture.lookup()),
            "turn: 3.2k in / 410 out · cache 2.9k · $0.004 · 2 tools · 6.1s · ctx 18%"
        );
        assert_eq!(
            turn_summary(&turn, 1, Duration::from_secs(1), None, &fixture.lookup()),
            "turn: 3.2k in / 410 out · cache 2.9k · $0.004 · 1 tool · 1.0s"
        );
    }

    #[test]
    fn session_summaries_break_totals_down_per_model() {
        let mut fixture = Fixture::new();
        fixture.catalog = Catalog::from_models(vec![
            aw::ModelInfo::new("claude-x").with_pricing(&Pricing::new(3.0, 15.0).with_cache(Some(0.3), None)),
        ]);
        let mut totals = Totals::default();
        totals.add(&completion(
            "anthropic",
            "claude-x",
            Usage::new(1_000, 200).with_cache(Some(4_000), Some(1_000)),
        ));
        totals.add(&completion(
            "openai",
            "gpt-x",
            Usage::new(500, 300).with_reasoning_tokens(120).with_cost_usd(0.01),
        ));
        totals.add(&completion("anthropic", "claude-x", Usage::new(1_000, 200)));
        let lines = session_summary(&totals, &fixture.lookup());
        assert_eq!(
            lines,
            [
                "usage: anthropic · claude-x · 2 requests · 2k in / 400 out · cache 4k read / 1k written · ~$0.02",
                "usage: openai · gpt-x · 1 request · 500 in / 300 out (120 reasoning) · $0.01",
                "usage: total · 3 requests · 2.5k in / 700 out (120 reasoning) · cache 4k read / 1k written · ~$0.03",
            ]
        );
        let mut one = Totals::default();
        one.add(&Completion::from(&Usage::new(1, 2)));
        assert_eq!(
            session_summary(&one, &Fixture::new().lookup()),
            ["usage: unknown model · 1 request · 1 in / 2 out"]
        );
    }

    #[test]
    fn the_context_summary_says_what_is_known_of_the_window() {
        let mut fixture = Fixture::new();
        let mut totals = Totals::default();
        assert_eq!(context_summary(&totals, &fixture.lookup()), None);
        totals.add(&completion(
            "anthropic",
            "claude-x",
            Usage::new(30_000, 200).with_cache(Some(6_000), None),
        ));
        assert_eq!(
            context_summary(&totals, &fixture.lookup()).as_deref(),
            Some("context: 36k tokens, window unknown")
        );
        fixture.windows.insert("claude-x".into(), 200_000);
        assert_eq!(
            context_summary(&totals, &fixture.lookup()).as_deref(),
            Some("context: 36k of 200k tokens (18%)")
        );
    }
}
