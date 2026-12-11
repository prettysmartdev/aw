---
name: aw-lifecycle-hooks
description: "Writes aw lifecycle hooks in Rust with aw-sdk: observers of session start, turn end, session end and errors, for logging, metrics or notifications. Use when creating or changing an aw component of kind `lifecycle`."
---

# aw lifecycle hooks

A lifecycle hook is notified of `LifecycleEvent::SessionStart`, `TurnEnd`, `SessionEnd` and `Error(message)`. Every lifecycle hook in the stack should see every event, so lifecycle hooks are middleware that call `next` after doing their part.

## A lifecycle hook

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
use aw::prelude::*;

/// Logs every turn's end.
#[derive(serde::Deserialize)]
struct Turns {}

#[aw::hook]
impl aw::Lifecycle for Turns {
    async fn notify(&self, event: LifecycleEvent, next: &Next<Self>) -> aw::Result<()> {
        if matches!(event, LifecycleEvent::TurnEnd) {
            aw::log!(info, "turn ended");
        }
        next.notify(event).await
    }
}
```

## Kind-specific guidance

- Pass every event on with `next.notify(event)`, also when your own handling fails.
- Keep it fast: the driver waits for the notification.
- Sending notifications elsewhere needs an `http` request in the attribute and a grant in the manifest.

## Build, test and add

```sh
aw new --kind context my-lifecycle   # then implement `aw::Lifecycle` instead
cd my-lifecycle && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_lifecycle.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize`, add `#[serde(deny_unknown_fields)]`, and wrap secrets in `aw::Secret<String>` (configured as `{ env = "NAME" }`).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
