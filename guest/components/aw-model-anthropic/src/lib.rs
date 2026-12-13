//! A model hook for the Anthropic Messages API, streaming text, thinking,
//! tool calls and usage.
//!
//! ```toml
//! [[hook]]
//! name = "anthropic"
//! kind = "model"
//! path = "components/aw_model_anthropic.wasm"
//! config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
//! permissions = { http = ["api.anthropic.com:443"] }
//! ```

use aw::Secret;
use aw::prelude::*;
use aw_provider_anthropic::{self as anthropic, Options};
use serde::Deserialize;

/// The hook's config. `model` and `effort` are settings: `--model` and
/// `--effort` set them for a session, `/model` and `/effort` change them
/// from the next turn.
#[derive(Deserialize, aw::Settings, aw::Config)]
#[serde(deny_unknown_fields)]
struct Anthropic {
    /// The model to use.
    #[setting(flag, runtime, command, values = models)]
    model: String,
    /// The API key, from a secret.
    api_key: Secret<String>,
    /// The most tokens to generate, unless the request says otherwise.
    #[serde(default = "default_max_tokens")]
    #[config(default = 64000)]
    max_tokens: u32,
    /// Where the API is; tests point it at a local server.
    #[serde(default = "default_base_url")]
    #[config(default = "https://api.anthropic.com")]
    base_url: String,
    /// How much effort the model spends: `low`, `medium`, `high`, `xhigh` or
    /// `max`; by default the model's own.
    #[setting(
        doc = "How much effort the model spends",
        flag,
        runtime,
        command,
        one_of = ["low", "medium", "high", "xhigh", "max"]
    )]
    #[config(one_of = ["low", "medium", "high", "xhigh", "max"])]
    effort: Option<String>,
}

fn default_max_tokens() -> u32 {
    64000
}

fn default_base_url() -> String {
    anthropic::BASE_URL.to_string()
}

#[aw::hook(
    permissions(http = ["api.anthropic.com:443"]),
    setup(
        id = "anthropic",
        label = "Anthropic",
        model = "model",
        models = ["claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
        key(env = "ANTHROPIC_API_KEY", config = "api_key"),
        endpoint(config = "base_url", default = "https://api.anthropic.com", env = "ANTHROPIC_BASE_URL"),
    ),
)]
impl Model for Anthropic {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let options = Options {
            model: self.model.clone(),
            max_tokens: self.max_tokens,
            effort: self.effort.clone(),
        };
        anthropic::complete(&self.base_url, self.api_key.expose(), &req, &options).await
    }

    async fn models(&self) -> aw::Result<Vec<ModelInfo>> {
        anthropic::list_models(&self.base_url, self.api_key.expose()).await
    }
}
