---
name: aw-output-hooks
description: "Writes aw output hooks in Rust with aw-sdk: renderers that show the model's streamed reply and the session's events (turns, tool activity, errors), and output middleware that observes them for logging, metrics or notifications. Use when creating or changing an aw component of kind `output`, or when asked to change how an aw agent's replies are displayed or recorded."
---

# aw output hooks

An output hook shows the session; it only observes. `render` shows each model reply as it streams, while the driver assembles the message from the same events with `aw::driver::render`. `notify` shows what happens in the session: `Event::SessionStart`, `SessionEnd`, `TurnStart`, `TurnEnd`, `Tool(ToolActivity)` for each tool call (`Started`, its live `Progress`, then `Finished` or `Refused`), `Error` for a failure that ended a turn, and `Custom`. Both methods default to passing the call down, so implement only what you show. The default output hook, `aw-output-cli`, renders Markdown in the terminal; its component also exports `prompt`, and one manifest entry joins both stacks as one instance.

## An output hook

Leave `next` out of a method to end the stack there; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Writes the reply's text to the terminal, and a line per tool call.
#[derive(serde::Deserialize)]
struct Plain {}

#[aw::hook(permissions(terminal))]
impl aw::Output for Plain {
    async fn render(&self, mut events: Events) -> aw::Result<()> {
        while let Some(event) = events.next().await {
            if let ModelEvent::TextDelta(text) = &event {
                aw::terminal::write(text).await?;
            }
        }
        aw::terminal::write("\n").await?;
        Ok(())
    }

    async fn notify(&self, event: Event) -> aw::Result<()> {
        if let Event::Tool(ToolActivity::Started(call)) = &event {
            let shown = aw::display::CallView::new(call).headline(&aw::display::Limits::LINE);
            aw::terminal::write_status(&format!("running {shown}\n")).await?;
        }
        Ok(())
    }
}
```

The host reports approved driver calls with `Started` and `Finished`. Check `run.result.is_interrupted()` on completion. A refusal can arrive on its own. Use `aw::display::CallView` to escape model data. For a live display, `aw::terminal::set_live(&lines)` replaces this hook's lines and `set_live(&[])` clears them. It needs `terminal = true` and draws nothing when stderr is redirected.

## Middleware

Take `next: &Next<Self>` and call it to pass the call to the next hook of the stack. A hook that only watches the session, for logging, metrics or notifications, implements `notify` and keeps the default `render`.

```rust
use aw::prelude::*;

/// Logs the end of each turn.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Turns {}

#[aw::hook]
impl aw::Output for Turns {
    async fn notify(&self, event: Event, next: &Next<Self>) -> aw::Result<()> {
        if matches!(event, Event::TurnEnd) {
            aw::log!(info, "turn ended");
        }
        next.notify(event).await
    }
}
```

## Showing a running tool

Between a call's `ToolActivity::Started` and its `Finished`, the driver sends `ToolActivity::Progress(update)`: `update.call_id` names the call, and `update.progress` is a `ToolProgress` with `output` (each `ToolOutput` a `stream`, `OutputStream::Stdout` or `Stderr`, and its `text`, carriage returns included), `status`, `done` (0.0 to 1.0) and `deadline` (`left_ms` from when it was sent, and `limit_ms`), each set only when the tool reported it. Draw it with `aw::terminal::set_live(&lines)`: lines the host draws under the cursor's line and redraws around everything else written, so they never enter the scrollback. Clear them with `set_live(&[])` before writing the call's final line.

```rust
use aw::prelude::*;

/// Shows the last line a running tool printed, under the cursor.
#[derive(serde::Deserialize)]
struct LastLine {}

#[aw::hook(permissions(terminal))]
impl aw::Output for LastLine {
    async fn notify(&self, event: Event, next: &Next<Self>) -> aw::Result<()> {
        match &event {
            Event::Tool(ToolActivity::Progress(update)) => {
                let last = update.progress.output.iter().rev().flat_map(|chunk| chunk.text.lines().rev()).next();
                if let Some(line) = last {
                    aw::terminal::set_live(&[format!("  │ {line}")])?;
                }
            }
            Event::Tool(ToolActivity::Finished(_) | ToolActivity::Refused(_)) => aw::terminal::set_live(&[])?,
            _ => {}
        }
        next.notify(event).await
    }
}
```

- `set_live` needs the `terminal` grant, as writing does (AW0223 without it). Each hook has its own slot of live lines, drawn in manifest order; a call replaces the whole slot.
- The host keeps only styling in live lines (no `\r`, erase-line or newlines), at most 20 lines, cuts each to the terminal's width, removes them at the end of every turn and when the instance ends, and draws nothing outside a chat or when stderr is not a terminal. Keep them few, and cut to the width yourself only for layout.
- Show what the tool reported and nothing else: progress is for the user, and the model sees only the result.
- An output hook built against `aw:hooks@0.1.0` never receives progress, and neither do the hooks after it in the stack.
- `guest/components/aw-output-cli` is the full version: a ticker with the elapsed time, status, percent and the deadline's last fifth, and a tail of `live_lines` lines (default 5).

## A status line

A middleware that watches completions and keeps a line under the input, as aw's `aw-status-usage` component does: it passes every event on through a channel while it reads them, then draws the line. Keep totals in `aw::State` so they survive the instance being re-created.

```rust
use aw::prelude::*;
use aw::status::{self, Color, Line, Span};

/// Output tokens of the session, under the input.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Tokens {}

const OUTPUT: aw::State<u64> = aw::State::new("output");

#[aw::hook(permissions(status = 1))]
impl aw::Output for Tokens {
    async fn render(&self, mut events: Events, next: &Next<Self>) -> aw::Result<()> {
        let (mut sender, shown) = Events::channel();
        let watch = async {
            let mut used = None;
            while let Some(event) = events.next().await {
                if let ModelEvent::Usage(usage) = &event {
                    used = Some(usage.output_tokens);
                }
                let _ = sender.send(event).await;
            }
            drop(sender);
            used
        };
        let (used, shown) = futures::join!(watch, next.render(shown));
        if let Some(tokens) = used {
            let total = OUTPUT.get()?.unwrap_or_default() + tokens;
            OUTPUT.set(&total)?;
            status::set(&[Line::new()
                .with(Span::new(format!("{total} out")))
                .with(Span::new(" · tokens").color(Color::Muted))])?;
        }
        shown
    }
}
```

`Usage::provider()` names the provider (`aw.provider`); `aw::model::models()` lists the model stack's models, whose `context_window()` and `pricing()` give the context fill and an estimated cost. Ask it once and keep the answer in state.

An output hook can offer commands and settings like any hook (the `aw-commands` skill): `aw-status-usage` answers `/usage` from an `#[aw::commands]` method that reads its state and returns `Outcome::done(text)`, marks `show_usage: bool` `#[setting(runtime, command = "show-usage")]`, so `/show-usage` alone switches it, and marks its line's fields `#[setting(runtime, json)]`, so `/set usage.fields ["tokens", "cost"]` re-creates it at the turn boundary with the new fields and the totals it kept in state.

## Kind-specific guidance

- Output never decides: what you return does not change the message, and a failure you return is reported after the driver has assembled it.
- A stream that ends without `ModelEvent::Stop` or `ModelEvent::Error` was cut short; say so. It was the user when `aw::terminal::interrupted()` completes, which it does at once after a Ctrl-C earlier in the turn, and otherwise the model: the answer ended early. The driver does not repeat it as `Event::Error`.
- `ModelEvent::Error` in the stream is the completion's failure; the driver does not repeat it as `Event::Error`.
- Write through `aw::terminal`, never stdout: `write` for the reply, `write_status` for transient lines; `aw::terminal::info()` says whether colour and a terminal are available. Writing needs `#[aw::hook(permissions(terminal))]` and `permissions = { terminal = true }` in the manifest; without the grant each write fails with `TerminalError::Io` (AW0223) and the user is told once. The host keeps colours and styling (`ESC [ … m`), `\r` and erase-line (`ESC [ 2K`) and removes every other control character and escape sequence, so never move the cursor or clear the screen. Style text with `aw::terminal::Style` (`Style::from(info.output).bold("…")`, `.dim`, `.cyan`, `.paint(Sgr::Yellow, …)`, plain without colour) and redraw a line with `aw::terminal::CLEAR_LINE`: they write only what the host keeps.
- In stdio mode (`aw -s`) stdout is a protocol channel: a hook that speaks the protocol writes its lines with `aw::stdio::write_line` (needs `permissions(stdio)`; see the input-hooks skill), and `aw::terminal` writes go to stderr. `aw::terminal::info().live` is true in a chat and in stdio mode: the session goes on after a failed turn.
- Match enums with a `_` arm: the SDK's types are `#[non_exhaustive]`.
- For lines that stay on screen, such as usage, cost and context fill, update them on `Event::TurnEnd` with `aw::status::set(&[Line::new().with(Span::new("ctx 18%").color(Color::Muted))])`. It needs `#[aw::hook(permissions(status = 1))]` and the manifest grant; more lines than granted are refused whole with `StatusError::Denied`, which `?` makes `aw::Error::Denied`. The host strips control characters, cuts to the width and draws nothing without a terminal, so pass plain text with a `Color`, never escape codes.
- Middleware passes every event on with `next`, also when its own handling fails. Keep it fast: the driver waits.

## Build, test and add

```sh
aw new --kind output [--middleware] my-output   # crate, test case and manifest entry
cd my-output && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_output.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
