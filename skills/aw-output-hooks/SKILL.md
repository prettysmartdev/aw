---
name: aw-output-hooks
description: "Writes aw output hooks in Rust with aw-sdk: renderers that show the model's streamed reply and tool activity, and output middleware that observes or transforms them. Use when creating or changing an aw component of kind `output`, or when asked to change how an aw agent's replies are displayed or recorded."
---

# aw output hooks

An output hook renders each model reply as it streams (`render`) and returns the assembled message and its tool calls as `Rendered`; `show_tool` shows a tool call's progress and result. The driver passes every reply through the head of the output stack, so the bottom output hook must assemble the message. The default output hook, `aw-output-cli`, renders Markdown in the terminal.

## An output hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Writes the reply's text to the terminal and assembles the message.
#[derive(serde::Deserialize)]
struct Plain {}

#[aw::hook]
impl aw::Output for Plain {
    async fn render(&self, mut events: Events) -> aw::Result<Rendered> {
        let mut message = aw::output::Assembler::default();
        while let Some(event) = events.next().await {
            if let ModelEvent::TextDelta(text) = &event {
                aw::terminal::write(text).await?;
            }
            message.push(event)?;
        }
        aw::terminal::write("\n").await?;
        Ok(message.finish())
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
#[aw::hook]
impl aw::Output for Count {
    async fn render(&self, events: Events, next: &Next<Self>) -> aw::Result<Rendered> {
        let rendered = next.render(events).await?;
        aw::log!(info, "rendered a message");
        Ok(rendered)
    }
}
```

## Kind-specific guidance

- Push every event into `aw::output::Assembler`, including ones you do not show: the driver needs the complete message and its tool calls.
- Write through `aw::terminal`, never stdout: `write` for the reply, `write_status` for transient lines; `aw::terminal::info()` says whether colour and a terminal are available.
- `show_tool` has a default that shows nothing; override it to show tool activity.
- An interrupted turn ends the stream early; finish the message with what arrived.

## Build, test and add

```sh
aw new --kind output [--middleware] my-output   # crate, test case and manifest entry
cd my-output && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_output.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize`, add `#[serde(deny_unknown_fields)]`, and wrap secrets in `aw::Secret<String>` (configured as `{ env = "NAME" }`).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
