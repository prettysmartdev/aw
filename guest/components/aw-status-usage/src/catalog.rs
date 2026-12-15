//! What is known of each model: its context window and prices, from the
//! hook's config and from the model stack's `models()`.

use std::collections::BTreeMap;

use aw::{ModelInfo, Pricing};
use serde::{Deserialize, Serialize};

/// A model as `models()` listed it, kept only when it says something
/// useful.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Known {
    pub id: String,
    pub context_window: Option<u64>,
    pub pricing: Option<Pricing>,
}

/// What `models()` answered, cached in state so it is asked once a session.
/// Empty when it failed or the stack cannot list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub models: Vec<Known>,
}

impl Catalog {
    /// The models of `listed` with a context window or prices.
    pub fn from_models(listed: Vec<ModelInfo>) -> Self {
        Self {
            models: listed
                .into_iter()
                .filter_map(|model| {
                    let known = Known {
                        context_window: model.context_window(),
                        pricing: model.pricing(),
                        id: model.id,
                    };
                    (known.context_window.is_some() || known.pricing.is_some()).then_some(known)
                })
                .collect(),
        }
    }
}

/// Prices from the hook's config, in US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, aw::ConfigShape)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Price {
    /// US dollars per million input tokens.
    input: f64,
    /// US dollars per million output tokens.
    output: f64,
    /// US dollars per million input tokens read from the cache.
    cache_read: Option<f64>,
    /// US dollars per million input tokens written to the cache.
    cache_write: Option<f64>,
}

impl From<Price> for Pricing {
    fn from(price: Price) -> Self {
        Pricing::new(price.input, price.output).with_cache(price.cache_read, price.cache_write)
    }
}

/// Looks models up: the config's tables first, then what `models()` said.
pub struct Lookup<'a> {
    pub prices: &'a BTreeMap<String, Price>,
    pub context_windows: &'a BTreeMap<String, u64>,
    pub catalog: &'a Catalog,
}

impl Lookup<'_> {
    /// The prices of `model`.
    pub fn pricing(&self, model: Option<&str>) -> Option<Pricing> {
        let model = model?;
        find(
            self.prices
                .iter()
                .map(|(id, price)| (id.as_str(), Pricing::from(*price))),
            model,
        )
        .or_else(|| {
            find(
                self.catalog
                    .models
                    .iter()
                    .filter_map(|known| Some((known.id.as_str(), known.pricing?))),
                model,
            )
        })
    }

    /// The context window of `model`.
    pub fn context_window(&self, model: Option<&str>) -> Option<u64> {
        let model = model?;
        find(
            self.context_windows.iter().map(|(id, tokens)| (id.as_str(), *tokens)),
            model,
        )
        .or_else(|| {
            find(
                self.catalog
                    .models
                    .iter()
                    .filter_map(|known| Some((known.id.as_str(), known.context_window?))),
                model,
            )
        })
    }
}

/// The value for `model`: its own entry, else that of the longest id the
/// model's id extends with `-`, as a dated snapshot extends its alias
/// (`claude-x-1-20260101` and `claude-x-1`).
fn find<'k, T>(entries: impl Iterator<Item = (&'k str, T)>, model: &str) -> Option<T> {
    let mut best: Option<(usize, T)> = None;
    for (id, value) in entries {
        if id == model {
            return Some(value);
        }
        let extends = model.strip_prefix(id).is_some_and(|rest| rest.starts_with('-'));
        if extends && best.as_ref().is_none_or(|(length, _)| id.len() > *length) {
            best = Some((id.len(), value));
        }
    }
    best.map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn price(input: f64) -> Price {
        Price {
            input,
            output: 1.0,
            cache_read: None,
            cache_write: None,
        }
    }

    #[test]
    fn listed_models_are_kept_only_with_a_window_or_prices() {
        let catalog = Catalog::from_models(vec![
            ModelInfo::new("a").with_context_window(200_000),
            ModelInfo::new("b"),
            ModelInfo::new("c").with_pricing(&Pricing::new(1.0, 2.0)),
        ]);
        let ids: Vec<&str> = catalog.models.iter().map(|known| known.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
    }

    #[test]
    fn the_config_overrides_what_models_said() {
        let catalog = Catalog::from_models(vec![
            ModelInfo::new("m")
                .with_context_window(100)
                .with_pricing(&Pricing::new(9.0, 9.0)),
            ModelInfo::new("listed").with_context_window(400),
        ]);
        let prices = BTreeMap::from([("m".to_string(), price(1.0))]);
        let windows = BTreeMap::from([("m".to_string(), 50)]);
        let lookup = Lookup {
            prices: &prices,
            context_windows: &windows,
            catalog: &catalog,
        };
        assert_eq!(lookup.pricing(Some("m")).map(|pricing| pricing.input), Some(1.0));
        assert_eq!(lookup.context_window(Some("m")), Some(50));
        assert_eq!(lookup.context_window(Some("listed")), Some(400));
        assert_eq!(lookup.pricing(Some("listed")), None);
        assert_eq!(lookup.context_window(None), None);
        assert_eq!(lookup.context_window(Some("other")), None);
    }

    #[test]
    fn a_dated_model_takes_the_entry_of_its_alias() {
        let entries = || [("claude-x", 1), ("claude-x-1", 2), ("gpt", 3)].into_iter();
        assert_eq!(find(entries(), "claude-x-1"), Some(2));
        assert_eq!(find(entries(), "claude-x-1-20260101"), Some(2));
        assert_eq!(find(entries(), "claude-x-2"), Some(1));
        assert_eq!(find(entries(), "gpt4"), None, "only at a `-`");
    }

    #[test]
    fn config_prices_reject_unknown_keys() {
        let price: Price = serde_json::from_str(r#"{"input":3,"output":15,"cache-read":0.3}"#).unwrap();
        assert_eq!(Pricing::from(price).cache_read, Some(0.3));
        assert!(serde_json::from_str::<Price>(r#"{"input":3,"output":15,"cache_read":0.3}"#).is_err());
    }
}
