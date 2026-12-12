# A provider hook

A provider maps aw's request to an HTTP API and its streamed reply back to model events. The `aw-provider-anthropic` and `aw-provider-openai` crates hold the clients aw's own model hooks use; depend on one next to `aw-sdk`. `aw-model-anthropic` is the reference:

```rust
use aw::prelude::*;
use aw_provider_anthropic::{self as anthropic, Options};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Claude {
    model: String,
    api_key: aw::Secret<String>,
    #[serde(default = "default_base_url")]
    base_url: String,
}

fn default_base_url() -> String {
    anthropic::BASE_URL.to_string()
}

#[aw::hook(permissions(http = ["api.anthropic.com:443"]))]
impl aw::Model for Claude {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let options = Options { model: self.model.clone(), max_tokens: 64000, effort: None };
        anthropic::complete(&self.base_url, self.api_key.expose(), &req, &options).await
    }
}
```

The manifest entry grants the host and passes the key from the environment:

```toml
[[hook]]
name = "anthropic"
kind = "model"
source = "aw:model-anthropic@0.1"
config = { model = "claude-opus-5-5", api_key = { env = "ANTHROPIC_API_KEY" } }
permissions = { http = ["api.anthropic.com:443"] }
```

For an OpenAI-compatible API (OpenAI, Ollama, vLLM, LM Studio), `aw_provider_openai::complete(base_url, key, &req, &options)` does the same; pass `None` as the key for a local server. `aw-model-openai` is the reference.

For another API:

1. Build the request body from `req.system`, `req.messages` (each with `role` and `parts`) and `req.tools` (`name`, `description`, `input_schema` as JSON text).
2. Send it with `aw::http`; a `base_url` config value lets tests point the hook at a local fake server.
3. Read the stream with `response.into_body().events()` and turn each server-sent event into `ModelEvent`s with an `aw::provider::Mapper`; `aw::provider::stream` runs it. End with `ModelEvent::Stop`: a stream without one reads as interrupted.
4. Map HTTP 429 and every 5xx (529 included) to `aw::Error::Unavailable`, which `aw-model-retry` retries, and other failures to `aw::Error::Backend` with the provider's message; `aw-provider-anthropic` and `aw-provider-openai` do so. `aw::Error::from(HttpError)` already makes an unreachable host or a timeout `Unavailable`.

Record a golden test against the real API once with `aw test --record -m <manifest>`; later runs replay `tests/<case>.transcript.json` offline.
