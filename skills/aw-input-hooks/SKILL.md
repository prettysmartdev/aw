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
- `read_line` returns the line as typed: slash commands are yours to dispatch. Answer your own (`/help`, `/quit`) yourself, and send every other `/word` line to the session's registry with `aw::commands::run(line).await`, which routes it to aw's `/set` and `/reload`, a setting's command such as `/model`, or the hook that offers it. It returns `Ok(None)` for a line that is not a command, such as `/etc/hosts: …`, which you send as a message; otherwise act on the `Outcome`: `Done(text)` shows the text and reads again, `Submit(message)` returns that message as the turn, `Choose(choice)` asks `choice.question` with `aw::prompt::ask` and runs `/<choice.command> <key>`, `Exit` returns `Ok(None)`. `CommandError::Unknown` means no one offers it: answer with a hint; `CommandError::Failed` was already shown to the user. `/help` lists `aw::commands::list().await` beside your own. `Ok(None)` from `read_line` means Ctrl-D or the end of a one-shot input; `TerminalError::Interrupted` means Ctrl-C cleared the line, so read again.
- To serve another program instead of a person, read its lines with `aw::stdio::read_line().await` (`Ok(None)` at the end of stdin) and answer with `aw::stdio::write_line(&json)`: one line each, no newline inside, at most 16 MiB. It works only in stdio mode (`aw -s`; `StdioError::Unavailable` otherwise, AW0241) and needs `#[aw::hook(permissions(stdio))]` and `permissions = { stdio = true }` (`StdioError::Denied`, AW0240). stdout is then yours alone: the terminal's writes go to stderr and `read_line` from `aw::terminal` sees the end of input. A protocol that also streams replies or answers questions exports `input`, `output` and `prompt` from one component so they share state, as `guest/components/aw-openresponses` does. A bad line is answered with the protocol's error, and the next line read; it never ends the session.
- Declare the slash commands you answer yourself in the attribute, `#[aw::hook(permissions(terminal), commands(help = "list these commands", quit = "end the chat"))]`, names without the `/`. The chat completes them, and every command in the registry, on Tab.

```rust
use aw::commands::{CommandError, Outcome};
use aw::prelude::*;

/// What one line typed at the prompt does.
async fn dispatch(line: &str) -> aw::Result<Option<Option<Message>>> {
    match aw::commands::run(line).await {
        Ok(None) => Ok(Some(Some(Message::user(line)))),
        Ok(Some(Outcome::Submit(message))) => Ok(Some(Some(message))),
        Ok(Some(Outcome::Exit)) => Ok(Some(None)),
        Ok(Some(Outcome::Done(text))) => {
            if let Some(text) = text {
                aw::terminal::write(&format!("{text}\n")).await?;
            }
            Ok(None)
        }
        Ok(Some(Outcome::Choose(choice))) => {
            let key = aw::prompt::ask(choice.question).await?;
            Box::pin(dispatch(&format!("/{} {key}", choice.command))).await
        }
        Ok(Some(_)) | Err(CommandError::Failed(_)) => Ok(None),
        Err(CommandError::Unknown(name)) => {
            aw::terminal::write(&format!("unknown command /{name}\n")).await?;
            Ok(None)
        }
        Err(error) => Err(aw::Error::Denied(error.to_string())),
    }
}
```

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
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and wrap secrets in `aw::Secret<String>` (configured as `{ env = "NAME" }`). aw then refuses a config the component cannot read before the hook starts (AW0146).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
