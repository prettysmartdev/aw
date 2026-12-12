//! What the session used: tokens and cost per `(provider, model)`, and how
//! full the last request left the context.

use aw::{Pricing, Usage};
use serde::{Deserialize, Serialize};

/// Token counts. Input counts only tokens neither read from nor written to
/// the cache, as [`Usage::input_tokens`] does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
}

impl Tokens {
    fn add(&mut self, other: &Tokens) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
    }

    /// What the request held: input, read from the cache and written to it.
    pub fn context(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    /// The cost of these tokens at `pricing`, in US dollars. Cached input
    /// without a price of its own is priced as input.
    pub fn estimate(&self, pricing: &Pricing) -> f64 {
        let per_token = |tokens: u64, price: f64| tokens as f64 * price / 1_000_000.0;
        per_token(self.input, pricing.input)
            + per_token(self.output, pricing.output)
            + per_token(self.cache_read, pricing.cache_read.unwrap_or(pricing.input))
            + per_token(self.cache_write, pricing.cache_write.unwrap_or(pricing.input))
    }
}

/// One completion, as its usage reported it.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub tokens: Tokens,
    /// The cost the provider reported.
    pub cost_usd: Option<f64>,
}

impl From<&Usage> for Completion {
    fn from(usage: &Usage) -> Self {
        Self {
            provider: usage.provider(),
            model: usage.model.clone(),
            tokens: Tokens {
                input: usage.input_tokens,
                output: usage.output_tokens,
                cache_read: usage.cache_read_tokens.unwrap_or_default(),
                cache_write: usage.cache_write_tokens.unwrap_or_default(),
                reasoning: usage.reasoning_tokens.unwrap_or_default(),
            },
            cost_usd: usage.cost_usd.filter(|cost| cost.is_finite() && *cost >= 0.0),
        }
    }
}

/// What one `(provider, model)` used.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelTotals {
    pub provider: Option<String>,
    pub model: Option<String>,
    /// How many completions it served.
    pub completions: u64,
    pub tokens: Tokens,
    /// The sum of the costs the provider reported.
    pub reported_usd: f64,
    /// The completions whose cost the provider did not report, and their
    /// tokens, to estimate from prices.
    pub unreported: u64,
    pub unreported_tokens: Tokens,
}

impl ModelTotals {
    /// The cost: reported when every completion's was, else estimated from
    /// `pricing`, else unknown.
    pub fn cost(&self, pricing: Option<&Pricing>) -> Cost {
        if self.unreported == 0 {
            return Cost::Reported(self.reported_usd);
        }
        match pricing {
            Some(pricing) => Cost::Estimated(self.reported_usd + self.unreported_tokens.estimate(pricing)),
            None => Cost::Unknown,
        }
    }
}

/// A cost in US dollars, and how sure it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cost {
    /// What the provider reported.
    Reported(f64),
    /// Estimated, at least in part, from prices.
    Estimated(f64),
    /// Not reported, and no prices to estimate from.
    Unknown,
}

impl Cost {
    /// The sum of two costs: unknown if either is, estimated if either is.
    pub fn plus(self, other: Cost) -> Cost {
        match (self, other) {
            (Cost::Unknown, _) | (_, Cost::Unknown) => Cost::Unknown,
            (Cost::Reported(a), Cost::Reported(b)) => Cost::Reported(a + b),
            (Cost::Reported(a) | Cost::Estimated(a), Cost::Reported(b) | Cost::Estimated(b)) => Cost::Estimated(a + b),
        }
    }
}

/// What the most recent completion was, for the status line.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Last {
    pub provider: Option<String>,
    pub model: Option<String>,
    /// The tokens its request held.
    pub context: u64,
}

/// What a session, or a turn, used, per `(provider, model)` in the order
/// they first served.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub models: Vec<ModelTotals>,
    pub last: Option<Last>,
}

impl Totals {
    /// Adds `completion`.
    pub fn add(&mut self, completion: &Completion) {
        let index = match self
            .models
            .iter()
            .position(|totals| totals.provider == completion.provider && totals.model == completion.model)
        {
            Some(index) => index,
            None => {
                self.models.push(ModelTotals {
                    provider: completion.provider.clone(),
                    model: completion.model.clone(),
                    ..ModelTotals::default()
                });
                self.models.len() - 1
            }
        };
        let totals = &mut self.models[index];
        totals.completions = totals.completions.saturating_add(1);
        totals.tokens.add(&completion.tokens);
        match completion.cost_usd {
            Some(cost) => totals.reported_usd += cost,
            None => {
                totals.unreported = totals.unreported.saturating_add(1);
                totals.unreported_tokens.add(&completion.tokens);
            }
        }
        self.last = Some(Last {
            provider: completion.provider.clone(),
            model: completion.model.clone(),
            context: completion.tokens.context(),
        });
    }

    /// Whether nothing was used yet.
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// The tokens of every model together.
    pub fn tokens(&self) -> Tokens {
        let mut tokens = Tokens::default();
        for totals in &self.models {
            tokens.add(&totals.tokens);
        }
        tokens
    }

    /// How many completions every model served together.
    pub fn completions(&self) -> u64 {
        self.models.iter().map(|totals| totals.completions).sum()
    }

    /// The cost of every model together, each priced by `pricing`.
    pub fn cost(&self, pricing: impl Fn(Option<&str>) -> Option<Pricing>) -> Cost {
        self.models
            .iter()
            .map(|totals| totals.cost(pricing(totals.model.as_deref()).as_ref()))
            .fold(Cost::Reported(0.0), Cost::plus)
    }
}

/// How full the context is, in percent of `window`, rounded.
pub fn fill(context: u64, window: u64) -> Option<u64> {
    (window > 0)
        .then(|| (u128::from(context) * 100 + u128::from(window) / 2) / u128::from(window))
        .map(|percent| u64::try_from(percent).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completion(provider: &str, model: &str, input: u64, output: u64, cost: Option<f64>) -> Completion {
        let mut usage = Usage::new(input, output)
            .with_cache(Some(100), Some(20))
            .with_model(model)
            .with_provider(provider)
            .with_reasoning_tokens(5);
        if let Some(cost) = cost {
            usage = usage.with_cost_usd(cost);
        }
        Completion::from(&usage)
    }

    #[test]
    fn totals_add_up_per_provider_and_model() {
        let mut totals = Totals::default();
        totals.add(&completion("anthropic", "a", 10, 1, None));
        totals.add(&completion("openai", "b", 20, 2, None));
        totals.add(&completion("anthropic", "a", 30, 3, None));
        assert_eq!(totals.models.len(), 2);
        let a = &totals.models[0];
        assert_eq!((a.completions, a.tokens.input, a.tokens.output), (2, 40, 4));
        assert_eq!(
            (a.tokens.cache_read, a.tokens.cache_write, a.tokens.reasoning),
            (200, 40, 10)
        );
        assert_eq!(totals.tokens().input, 60);
        assert_eq!(totals.completions(), 3);
        assert_eq!(
            totals.last,
            Some(Last {
                provider: Some("anthropic".into()),
                model: Some("a".into()),
                context: 30 + 100 + 20,
            })
        );
        let mut same_model = Totals::default();
        same_model.add(&completion("openai", "m", 1, 1, None));
        same_model.add(&completion("ollama", "m", 1, 1, None));
        assert_eq!(same_model.models.len(), 2, "a model is kept apart per provider");
    }

    #[test]
    fn the_reported_cost_comes_first_then_an_estimate_then_none() {
        let pricing = Pricing::new(3.0, 15.0).with_cache(Some(0.3), Some(3.75));
        let mut reported = Totals::default();
        reported.add(&completion("p", "m", 1000, 100, Some(0.5)));
        assert_eq!(reported.cost(|_| Some(pricing)), Cost::Reported(0.5));
        assert_eq!(reported.cost(|_| None), Cost::Reported(0.5));

        let mut estimated = Totals::default();
        estimated.add(&completion("p", "m", 1_000_000, 100_000, None));
        // 1M input at $3, 100k output at $15, 100 read at $0.3, 20 written at $3.75.
        let expected = 3.0 + 1.5 + 100.0 * 0.3 / 1e6 + 20.0 * 3.75 / 1e6;
        match estimated.cost(|_| Some(pricing)) {
            Cost::Estimated(cost) => assert!((cost - expected).abs() < 1e-12, "{cost}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(estimated.cost(|_| None), Cost::Unknown);

        let mut mixed = reported.clone();
        mixed.add(&completion("p", "m", 1_000_000, 0, None));
        match mixed.cost(|_| Some(Pricing::new(2.0, 0.0))) {
            Cost::Estimated(cost) => assert!((cost - (0.5 + 2.0 + 120.0 * 2.0 / 1e6)).abs() < 1e-12, "{cost}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(mixed.cost(|_| None), Cost::Unknown, "part unreported, no prices");
        assert_eq!(Totals::default().cost(|_| None), Cost::Reported(0.0));
    }

    #[test]
    fn costs_of_models_add_up_to_the_least_sure() {
        assert_eq!(Cost::Reported(1.0).plus(Cost::Reported(2.0)), Cost::Reported(3.0));
        assert_eq!(Cost::Reported(1.0).plus(Cost::Estimated(2.0)), Cost::Estimated(3.0));
        assert_eq!(Cost::Estimated(1.0).plus(Cost::Unknown), Cost::Unknown);
        let mut totals = Totals::default();
        totals.add(&completion("p", "priced", 1_000_000, 0, None));
        totals.add(&completion("p", "reported", 1, 1, Some(0.25)));
        let cost = totals.cost(|model| (model == Some("priced")).then(|| Pricing::new(1.0, 1.0)));
        assert!(matches!(cost, Cost::Estimated(cost) if (cost - 1.25 - 120.0 / 1e6).abs() < 1e-12));
    }

    #[test]
    fn negative_or_odd_reported_costs_are_ignored() {
        let usage = Usage::new(1, 1).with_cost_usd(-1.0);
        assert_eq!(Completion::from(&usage).cost_usd, None);
        assert_eq!(
            Completion::from(&Usage::new(1, 1).with_cost_usd(f64::NAN)).cost_usd,
            None
        );
    }

    #[test]
    fn the_context_fill_is_a_rounded_percent() {
        assert_eq!(fill(36_000, 200_000), Some(18));
        assert_eq!(fill(1, 200), Some(1), "0.5% rounds up");
        assert_eq!(fill(250, 200), Some(125));
        assert_eq!(fill(10, 0), None);
        assert_eq!(fill(u64::MAX, 1), Some(u64::MAX));
    }
}
