---
name: aw-prompt-hooks
description: "Writes aw prompt hooks in Rust with aw-sdk: the way hooks ask the user a question with fixed answers, such as a gate's approval. Use when creating or changing an aw component of kind `prompt`, or when asked to make an aw agent run unattended or answer from policy."
---

# aw prompt hooks

A prompt hook answers a `Question` (text, choices as key and label, an optional default key) with the key of the chosen answer. Any hook asks through `aw::prompt::ask`; the default prompt hook asks with a single keypress in the terminal. When the stack runs out the call fails as `unsupported`.

For approvals, `question.tool_call()` returns the full call when the gate supplied it. Use `aw::display::CallView` to escape it for display. The default prompt uses the first line of the question as its heading and renders the arguments itself. `question.needs_confirm(key)` says an answer takes effect only after a second, explicit confirmation (the default prompt waits for Enter): honour it, since the gate set it for an answer such as "always" that a stray key must not give.

## A prompt hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Answers every question with its default, for unattended runs.
#[derive(serde::Deserialize)]
struct Unattended {}

#[aw::hook]
impl aw::Prompt for Unattended {
    async fn ask(&self, question: Question) -> aw::Result<String> {
        question.default_key.ok_or(aw::Error::Unsupported)
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
use aw::prelude::*;

/// Logs every answer the user gives.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Remember {}

#[aw::hook]
impl aw::Prompt for Remember {
    async fn ask(&self, question: Question, next: &Next<Self>) -> aw::Result<String> {
        let answer = next.ask(question).await?;
        aw::log!(info, "answered {answer}");
        Ok(answer)
    }
}
```

## Kind-specific guidance

- Always return one of the question's choice keys.
- Asking in the terminal needs `#[aw::hook(permissions(terminal))]` and `permissions = { terminal = true }` in the manifest; without the grant `read_key` and `write` fail with `TerminalError::Io` (AW0223).
- `aw::terminal::read_key()` returns `Key::Char`, `Enter`, `Escape`, `Tab`, the arrows (`Up`, `Down`, `Left`, `Right`) and `Key::Named` for keys such as `page-up` or `f1` (`key.is_named("page-up")`). Match with a `_` arm: `Key` is `#[non_exhaustive]`.
- Without a person to ask, return the default or `aw::Error::Unsupported`; never invent consent.
- `question.source` says who asks. aw sets it to the asking hook's name for every hook but a gate, which names the hook whose call it asks about, so show it as it is and do not take a name from the question's text.

## Build, test and add

```sh
aw new --kind prompt [--middleware] my-prompt   # crate, test case and manifest entry
cd my-prompt && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_prompt.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
