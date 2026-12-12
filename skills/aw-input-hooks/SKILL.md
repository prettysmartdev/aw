---
name: aw-input-hooks
description: "Writes aw input hooks in Rust with aw-sdk: sources of user messages such as the terminal, a file, a queue or a scripted list, and input middleware that rewrites or filters them. Use when creating or changing an aw component of kind `input`."
---

# aw input hooks

An input hook returns the next user message, or `None` when there is no more input and the session should end. The driver calls the head of the input stack once per turn. When the stack runs out there is no more input.

## An input hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Reads messages from the terminal.
#[derive(serde::Deserialize)]
struct Line {}

#[aw::hook(permissions(terminal))]
impl aw::Input for Line {
    async fn next(&self) -> aw::Result<Option<Message>> {
        Ok(aw::terminal::read_line("> ").await?.map(Message::user))
    }
}
```

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack, before or after changing it.

```rust
use aw::prelude::*;

/// Trims the white space around each message.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Trim {}

#[aw::hook]
impl aw::Input for Trim {
    async fn next(&self, next: &Next<Self>) -> aw::Result<Option<Message>> {
        Ok(next.next().await?.map(|message| Message::user(message.text().trim())))
    }
}
```

## Kind-specific guidance

- Return `Ok(None)` to end the session cleanly; an error ends it with that error.
- Read the terminal only through `aw::terminal`, which keeps line editing and history in the host. Reading and writing it needs `#[aw::hook(permissions(terminal))]` and `permissions = { terminal = true }` in the manifest; without the grant each call fails with `TerminalError::Io` (AW0223). `aw::terminal::info()` needs no grant. Style the prompt and hints with `aw::terminal::Style` (`Style::from(info.output).bold("›")`), which writes only the styling the host keeps.
- `read_line` returns the line as typed: slash commands are yours to dispatch. Handle `/help` and `/quit` as `aw-input-stdin` does, answer an unknown `/word` with a hint through `write_status`, and send a line like `/etc/hosts: …` as a message. `Ok(None)` means Ctrl-D or the end of a one-shot input; `TerminalError::Interrupted` means Ctrl-C cleared the line, so read again.
- Declare the slash commands you dispatch in the attribute, `#[aw::hook(permissions(terminal), commands(help = "list these commands", quit = "end the chat"))]`, names without the `/`. The chat completes them on Tab; aw never dispatches them itself.
- Keep anything that must outlive the component instance, such as a read position, in `aw::State<T>`.

## Build, test and add

```sh
aw new --kind input [--middleware] my-input   # crate, test case and manifest entry
cd my-input && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_input.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize`, add `#[serde(deny_unknown_fields)]`, and wrap secrets in `aw::Secret<String>` (configured as `{ env = "NAME" }`).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
