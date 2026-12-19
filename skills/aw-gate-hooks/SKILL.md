---
name: aw-gate-hooks
description: "Writes aw gate hooks in Rust with aw-sdk: policies that allow, rewrite or deny each tool call before it runs. Use when creating or changing an aw component of kind `gate`, or when asked to restrict or auto-approve what an aw agent's tools may do."
---

# aw gate hooks

aw asks the gates about every tool call before it runs, whichever hook makes it; no driver or tool asks them itself. A gate decides: `Decision::Allow(call)` (possibly rewritten) or `Decision::Deny(reason)`. It gets a `CheckRequest`: the `call`, the `spec` of the tool called when it was offered, the `origin` of the call (the hook that made it, set by aw; none when the driver made it for the model), and `ext`. A rewrite may change the arguments but not the tool: an `Allow` naming another tool is refused and nothing runs. A middleware with no opinion returns what `next.check(request)` decides; the built-in end of the stack denies. The default gate, `aw-gate-ask`, asks the user.

## A gate hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Allows tools whose name starts with `read` and denies the rest.
#[derive(serde::Deserialize)]
struct ReadOnly {}

#[aw::hook]
impl aw::Gate for ReadOnly {
    async fn check(&self, request: CheckRequest) -> aw::Result<Decision> {
        if request.call.name.starts_with("read") {
            Ok(Decision::Allow(request.call))
        } else {
            Ok(Decision::Deny("this agent may only read".into()))
        }
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
use aw::prelude::*;

/// Denies deleting tools and leaves every other call to the next gate.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NoDelete {}

#[aw::hook]
impl aw::Gate for NoDelete {
    async fn check(&self, request: CheckRequest, next: &Next<Self>) -> aw::Result<Decision> {
        if request.call.name.starts_with("delete") {
            return Ok(Decision::Deny("deleting is not allowed".into()));
        }
        next.check(request).await
    }
}
```

## Kind-specific guidance

- Deny by default: when unsure, return `next.check(request)` (a middleware) or `Deny` (a terminal gate), never `Allow`.
- `request.call.arguments` is JSON text; parse it with `serde_json` and decide on the parsed values, not on substrings.
- The deny reason is shown to the user and the model; say what was refused and why in one sentence.
- A gate cannot call tools: aw answers `aw::tools::call` from a gate with `Err(aw::Error::Denied(..))` unless the component also implements `Tools` and joins that stack.
- For approval, use `aw::display::CallView` to build a safe first line naming the tool and a preview of its arguments below. Attach `.with_tool_call(&call)` so prompts can expand the preview and protocol clients can inspect the arguments.
- To ask the user, call `aw::prompt::ask(Question::new(..).choice("y", "yes").choice("n", "no"))` instead of reading the terminal; add `.source(origin)` when the call has an `origin`, so the user sees who asks.
- An answer that reaches past the one call, such as "always", takes `.confirm_choice("a")`: the prompt then accepts it only after Enter, so a key typed ahead cannot give it. Say in its label what it covers (`always, every shell call this session`), and remember it per tool, `origin` and `spec` (a hash of its description and input schema will do), not per tool name alone: a gate is not told when the tools change, so the spec in the request is how it sees that an MCP server changed a tool or that another hook now answers the name. Ignore a stored answer you cannot read rather than fail the check.
- `CallView` never hides a shell `command` or a program's `args` behind a size marker; other binary-like values show as `<base64, 3.5 KB>` in a preview and in full with `view.full()`.

## Build, test and add

```sh
aw new --kind gate [--middleware] my-gate   # crate, test case and manifest entry
cd my-gate && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_gate.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
