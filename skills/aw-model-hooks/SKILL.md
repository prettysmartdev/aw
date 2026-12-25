---
name: aw-model-hooks
description: "Writes aw model hooks and model middleware in Rust with aw-sdk: providers that turn a request into streamed model events, and wrappers that rewrite requests, retry, cache or answer some calls themselves. Use when creating or changing an aw component of kind `model`, or when asked to connect aw to a model API."
---

# aw model hooks

A model hook turns a `Request` (system lines, messages, offered tools, params) into a stream of `ModelEvent`s: `TextDelta`, `ThinkingDelta`, `RedactedThinking`, tool calls, `Custom`, `Usage` and a final `Stop`. The driver calls the head of the model stack once per request. A completion always returns a stream: every failure, also one before anything streamed, is its `ModelEvent::Error`; an `Err` a hook returns becomes that event. When the stack runs out the stream is an `unsupported` error, so the bottom model hook must answer.

## A model hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Replies with the last user message.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Echo {}

#[aw::hook]
impl aw::Model for Echo {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let text = req.messages.last().map(Message::text).unwrap_or_default();
        Ok(Events::new([ModelEvent::TextDelta(text), ModelEvent::Stop(StopReason::EndTurn)]))
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it. `next` is always the hook below in the same stack: `uses` does not apply to the kind a hook joins, so a model middleware cannot send a call to another named model stack.

```rust
use aw::prelude::*;

/// Asks for short answers.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Short {}

#[aw::hook]
impl aw::Model for Short {
    async fn complete(&self, mut req: Request, next: &Next<Self>) -> aw::Result<Events> {
        req.system.push("Answer in one sentence.".into());
        Ok(next.complete(req).await)
    }
}
```

## Kind-specific guidance

- A middleware that must see every call of the stack asks to stand first in it with `#[aw::hook(outermost)]` on its `impl`. It moves nothing: `aw check` warns when a manifest puts another hook above it.
- Providers: `aw::http` sends requests over `wasi:http`; `response.into_body().events()` reads Server-Sent Events. `aw_provider_anthropic::complete` (crate `aw-provider-anthropic`) maps a request to the Anthropic Messages API and `aw_provider_openai::complete` (crate `aw-provider-openai`) to any OpenAI-compatible Chat Completions API (OpenAI, Ollama, vLLM); see [references/provider.md](references/provider.md).
- Stream as you receive: build `Events` from an `aw::EventSender` instead of collecting the whole reply. Middleware that must do no work, nor send anything, for a reader that has gone builds them with `Events::on_demand` from a stream.
- Always end with exactly one `ModelEvent::Stop`. Map the provider's stop reasons to `EndTurn`, `ToolUse`, `MaxTokens` and `Refusal`, and any other to `StopReason::Other(name)`.
- Fill `Usage::reasoning_tokens` when the provider counts them. Data the types have no field for goes in `ext` (namespaced keys, JSON values) or a `Custom` event, never in text.
- Report a retryable failure (rate limit, overload) as `aw::Error::Unavailable` so `aw-model-retry` can retry it.

## Setup presets and `models()`

Give a provider hook `setup(…)` presets so `aw init --model <source>` and `aw add` can configure it: the provider's `id` and `label`, the config key the model id goes in (`model`), the suggested `models` (first is recommended), and optionally `key(env, config)` for the API key variable, `endpoint(config, default, env)` for the API's URL and a variable that moves it, `http = ["host:443"]` for other hosts and `config(name = value, …)` for literal config. The hook is offered `http` grants for the endpoint and `http`. Several presets may share one component.

```rust
use aw::prelude::*;
use aw_provider_openai::{self as openai, Options};

/// A model at an OpenAI-compatible API.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Example {
    model: String,
    api_key: aw::Secret<String>,
    base_url: String,
}

#[aw::hook(
    setup(
        id = "example",
        label = "Example",
        model = "model",
        models = ["example-large", "example-small"],
        key(env = "EXAMPLE_API_KEY", config = "api_key"),
        endpoint(config = "base_url", default = "https://api.example.com/v1", env = "EXAMPLE_BASE_URL"),
    ),
)]
impl aw::Model for Example {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let key = Some(self.api_key.expose().as_str());
        openai::complete(&self.base_url, key, &req, &Options::new(self.model.clone())).await
    }

    /// The models this key can use, best first.
    async fn models(&self) -> aw::Result<Vec<ModelInfo>> {
        openai::list_models(&self.base_url, Some(self.api_key.expose().as_str())).await
    }
}
```

- Implement `models()` by asking the provider (`aw_provider_anthropic::list_models`, `aw_provider_openai::list_models`); give each `ModelInfo` its context window with `.with_context_window(tokens)` and its prices with `.with_pricing(&aw::Pricing::new(input, output))` (US dollars per million tokens) where the provider says, so the status line shows context fill and cost. Name the provider in usage with `Usage::with_provider("name")` (`aw.provider`); the provider crates do. Without it, a hook with presets lists their models and one without returns `Unsupported`; a middleware passes it on.
- Setup runs `models()` sandboxed with exactly the preset's grants, only when the key variable is set, and falls back to the preset's models if it fails.
- Preset `config` holds literal values only, never secrets: the key always comes from `key(env, …)` as `{ env = "NAME" }`.

## Settings: `--model` and `/model`

Derive `aw::Settings` and mark the model field so users can pick the model with `--model`, `/model <id>` or the `/model` picker, and any other knob the same way. `values = models` makes the picker list what your `models()` returns, else your presets' `models`. A change applies at the next turn, in a new instance with the new config; the conversation carries over.

```rust
use aw::prelude::*;
use aw_provider_anthropic::{self as anthropic, Options};

#[derive(serde::Deserialize, aw::Settings)]
#[serde(deny_unknown_fields)]
struct Claude {
    /// The model to use.
    #[setting(flag, runtime, command, values = models)]
    model: String,
    /// How much effort the model spends
    #[setting(flag, runtime, command, one_of = ["low", "medium", "high"])]
    effort: Option<String>,
    api_key: aw::Secret<String>,
}

#[aw::hook]
impl aw::Model for Claude {
    async fn complete(&self, req: Request) -> aw::Result<Events> {
        let options = Options {
            model: self.model.clone(),
            max_tokens: 64000,
            effort: self.effort.clone(),
        };
        anthropic::complete(anthropic::BASE_URL, self.api_key.expose(), &req, &options).await
    }
}
```

- Never mark a `Secret` field: the derive refuses it, and aw never lets a flag or `/set` read the environment.
- Name a provider-specific key after what users know: `#[setting(flag = "effort", runtime, command = "effort", …)] reasoning_effort` keeps the config key but offers `--effort`.

## Build, test and add

```sh
aw new --kind model [--middleware] my-model   # crate, test case and manifest entry
cd my-model && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_model.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- Send events as they come. aw passes one event between hooks only up to 4 MiB: a larger one does not cross, and the reader gets an `error` event instead. A reply that large goes out as several `TextDelta`s.
- No `unsafe`: hook crates deny `unsafe_code`.
