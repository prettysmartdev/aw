---
name: aw-gate-hooks
description: "Writes aw gate hooks in Rust with aw-sdk: policies that allow, rewrite, deny or pass on each tool call before it runs. Use when creating or changing an aw component of kind `gate`, or when asked to restrict or auto-approve what an aw agent's tools may do."
---

# aw gate hooks

A gate decides on each tool call before it runs: `Decision::Allow(call)` (possibly rewritten), `Decision::Deny(reason)`, or `Decision::Pass` to leave it to the gates below. The first decision other than `Pass` wins; when every gate passes, the built-in terminal denies. The default gate, `aw-gate-ask`, asks the user.

## A gate hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Allows tools whose name starts with `read` and denies the rest.
#[derive(serde::Deserialize)]
struct ReadOnly {}

#[aw::hook]
impl aw::Gate for ReadOnly {
    async fn check(&self, call: ToolCall) -> aw::Result<Decision> {
        if call.name.starts_with("read") {
            Ok(Decision::Allow(call))
        } else {
            Ok(Decision::Deny("this agent may only read".into()))
        }
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
#[aw::hook]
impl aw::Gate for NoDelete {
    async fn check(&self, call: ToolCall, next: &Next<Self>) -> aw::Result<Decision> {
        if call.name.starts_with("delete") {
            return Ok(Decision::Deny("deleting is not allowed".into()));
        }
        next.check(call).await
    }
}
```

## Kind-specific guidance

- Deny by default: when unsure, return `Pass` (a middleware) or `Deny` (a terminal gate), never `Allow`.
- `call.arguments` is JSON text; parse it with `serde_json` and decide on the parsed values, not on substrings.
- The deny reason is shown to the user and the model; say what was refused and why in one sentence.
- To ask the user, call `aw::prompt::ask(Question::new(..).choice("y", "yes").choice("n", "no"))` instead of reading the terminal.

## Build, test and add

```sh
aw new --kind gate [--middleware] my-gate   # crate, test case and manifest entry
cd my-gate && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_gate.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize`, add `#[serde(deny_unknown_fields)]`, and wrap secrets in `aw::Secret<String>` (configured as `{ env = "NAME" }`).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
