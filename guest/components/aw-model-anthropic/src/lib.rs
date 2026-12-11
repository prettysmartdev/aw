//! A model hook for the Anthropic Messages API, streaming text, thinking,
//! tool calls and usage.
//!
//! ```toml
//! [[hook]]
//! name = "anthropic"
//! kind = "model"
//! path = "components/aw_model_anthropic.wasm"
//! config = { model = "claude-sonnet-4-5", api_key = "${ANTHROPIC_API_KEY}" }
//! permissions = { http = ["api.anthropic.com:443"] }
//! ```

use aw::Secret;
use aw::anthropic::{self, Options};
use aw::prelude::*;
use serde::Deserialize;

/// The hook's config.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Anthropic {
    /// The model to use.
    model: String,
    /// The API key, from a secret.
    api_key: Secret<String>,
    /// The most tokens to generate, unless the request says otherwise.
    #[serde(default = "default_max_tokens")]
    max_tokens: u32,
    /// Where the API is; tests point it at a local server.
    #[serde(default = "default_base_url")]
    base_url: String,
    /// Tokens the model may think for before answering; none turns extended
    /// thinking off.
    thinking_budget: Option<u32>,
}

fn default_max_tokens() -> u32 {
    8192
}

fn default_base_url() -> String {
    anthropic::BASE_URL.to_string()
}

#[aw::hook]
impl Model for Anthropic {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let options = Options {
            model: self.model.clone(),
            max_tokens: self.max_tokens,
            thinking_budget: self.thinking_budget,
        };
        anthropic::complete(&self.base_url, self.api_key.expose(), &req, &options).await
    }
}
