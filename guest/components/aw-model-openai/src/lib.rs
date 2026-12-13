//! A model hook for the OpenAI Chat Completions API and the servers that
//! speak it, such as Ollama, vLLM and LM Studio, streaming text, reasoning,
//! tool calls and usage.
//!
//! ```toml
//! [[hook]]
//! name = "openai"
//! kind = "model"
//! path = "components/aw_model_openai.wasm"
//! config = { model = "gpt-6.2-astra", api_key = { env = "OPENAI_API_KEY" } }
//! permissions = { http = ["api.openai.com:443"] }
//! ```
//!
//! A local Ollama needs no key:
//!
//! ```toml
//! config = { model = "qwen3:8b", base_url = "http://localhost:11434/v1" }
//! permissions = { http = ["localhost:11434"] }
//! ```

use aw::Secret;
use aw::prelude::*;
use aw_provider_openai::{self as openai, Options};
use serde::Deserialize;

/// The hook's config.
#[derive(Deserialize, aw::Settings, aw::Config)]
#[serde(deny_unknown_fields)]
struct OpenAi {
    /// The model to use.
    #[setting(flag, runtime, command, values = models)]
    model: String,
    /// The API key, from a secret; local servers need none.
    api_key: Option<Secret<String>>,
    /// Where the API is, ending in `/v1`.
    #[serde(default = "default_base_url")]
    #[config(default = "https://api.openai.com/v1")]
    base_url: String,
    /// The most tokens to generate, unless the request says otherwise; by
    /// default the server's own limit.
    max_tokens: Option<u32>,
    /// How much the model reasons: `minimal`, `low`, `medium` or `high`; by
    /// default the model's own.
    #[setting(
        doc = "How much the model reasons",
        flag = "effort",
        runtime,
        command = "effort",
        one_of = ["minimal", "low", "medium", "high"]
    )]
    #[config(one_of = ["minimal", "low", "medium", "high"])]
    reasoning_effort: Option<String>,
    /// The provider usage names, such as `ollama`; by default `openai` for
    /// OpenAI, `ollama` for a server on Ollama's port, else the server's
    /// host.
    provider: Option<String>,
}

fn default_base_url() -> String {
    openai::BASE_URL.to_string()
}

#[aw::hook(
    setup(
        id = "openai",
        label = "OpenAI",
        model = "model",
        models = ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"],
        key(env = "OPENAI_API_KEY", config = "api_key"),
        endpoint(config = "base_url", default = "https://api.openai.com/v1", env = "OPENAI_BASE_URL"),
    ),
    setup(
        id = "ollama",
        label = "Ollama",
        model = "model",
        models = ["qwen3:8b", "llama3.1:8b"],
        endpoint(config = "base_url", default = "http://localhost:11434/v1", env = "OLLAMA_HOST"),
        config(provider = "ollama"),
    ),
)]
impl Model for OpenAi {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let options = Options {
            model: self.model.clone(),
            max_tokens: self.max_tokens,
            reasoning_effort: self.reasoning_effort.clone(),
            provider: self.provider.clone(),
        };
        let api_key = self.api_key.as_ref().map(|key| key.expose().as_str());
        openai::complete(&self.base_url, api_key, &req, &options).await
    }

    async fn models(&self) -> aw::Result<Vec<ModelInfo>> {
        let api_key = self.api_key.as_ref().map(|key| key.expose().as_str());
        openai::list_models(&self.base_url, api_key).await
    }
}
