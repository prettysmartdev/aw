---
name: aw-context-hooks
description: "Writes aw context hooks in Rust with aw-sdk: steps that prepare each model request by adding system lines, trimming or summarising history, or injecting retrieved material. Use when creating or changing an aw component of kind `context`, or when asked to change what an aw agent's model sees."
---

# aw context hooks

A context hook takes the request the driver is about to send and returns it prepared: system lines, messages, offered tools. Context hooks stack: a middleware usually lets the hooks below prepare first, then adds its part. When the stack runs out the request comes back unchanged.

## A context hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Adds a line to the system prompt.
#[derive(serde::Deserialize)]
struct Persona {}

#[aw::hook]
impl aw::Context for Persona {
    async fn prepare(&self, mut req: Request) -> aw::Result<Request> {
        req.system.push("You are a helpful assistant.".into());
        Ok(req)
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
use aw::prelude::*;

/// Tells the model which project it works on.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    name: String,
}

#[aw::hook]
impl aw::Context for Project {
    async fn prepare(&self, req: Request, next: &Next<Self>) -> aw::Result<Request> {
        let mut req = next.prepare(req).await?;
        req.system.push(format!("You are working on {}.", self.name));
        Ok(req)
    }
}
```

## Kind-specific guidance

- Keep it deterministic and cheap: it runs before every model call.
- For a prompt kept in a file, or a fixed one, write no hook: add aw's `aw:context-system@0.2` with `config = { file = "AGENTS.md" }` and a read-only `fs` grant of the file's directory, or with `config = { text = "…" }` and no grant. One entry per prompt; they come in manifest order, before the default prompt. The file is read for each request, so an edit needs no reload. `required = false` lets a missing file add nothing.
- To summarise with a model, call `aw::model::complete` and point the hook's model calls at a cheaper stack with `uses = { model = "cheap" }` in the manifest.
- Keep state across turns in `aw::State<T>`; its keys are the hook's own, so no prefix is needed.
- Read the conversation with `aw::Conversation::load()`. To compact it for good, `aw::Conversation::replace` it: that needs `#[aw::hook(permissions(conversation = "write"))]` and the grant in the manifest.
- Never drop the last user message or a tool result the model is waiting for.

## Build, test and add

```sh
aw new --kind context [--middleware] my-context   # crate, test case and manifest entry
cd my-context && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_context.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
