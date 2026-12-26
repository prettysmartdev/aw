---
name: aw-driver-hooks
description: "Writes aw driver hooks in Rust with aw-sdk: the agent loop itself, which reads input, prepares requests, calls the model, runs tools (which aw gates) and renders output. Use when creating or changing an aw component of kind `driver`, or when asked for an aw agent with a different loop."
---

# aw driver hooks

The driver runs the session: `run` returns when the session is over. A session has exactly one driver and drivers do not stack, so there is no driver middleware. It reaches every other kind through the heads of their stacks: `aw::input::next`, `aw::context::prepare`, `aw::model::complete`, `aw::driver::run_tool` (or `aw::tools::call`) and `aw::output::notify`. aw sends every tool call through the gates itself, so a driver never calls `aw::gate::check`. `aw::driver::render` shows a completion with the output stack while it assembles the message: output only observes.

## A driver hook

Leave `next` out of the method to end the stack; `#[aw::hook]` adds it.

```rust
use aw::prelude::*;

/// Answers each message of input until it ends, without tools.
#[derive(serde::Deserialize)]
struct Chat {}

#[aw::hook]
impl aw::Driver for Chat {
    async fn run(&self) -> aw::Result<()> {
        aw::driver::close_dangling_calls()?;
        while let Some(message) = aw::input::next().await? {
            aw::Conversation::append(&message)?;
            let messages = aw::Conversation::load().into_messages();
            let req = aw::context::prepare(Request::new(messages)).await?;
            let events = aw::model::complete(req).await;
            let completion = aw::driver::render(events).await?;
            aw::Conversation::append(&completion.message)?;
        }
        Ok(())
    }
}
```

## Kind-specific guidance

- Run each tool call the model makes with `aw::driver::run_tool(call)`, and never ask the gates yourself: aw gates every call before the tool runs, and a driver that also calls `aw::gate::check` makes the gates run twice. aw reports `started` and `finished` for each allowed call itself, with the duration it measured. `run_tool` relays the call's live progress (throttled to one item per call every 100 ms) and reports `refused` to the output stack, never to the conversation, and returns a `ToolOutcome`: `Ran(result)`, `Refused(reason)` (give the model a refused result with that reason), or `Interrupted { duration_ms }` when the user pressed Ctrl-C, after which the driver records `ToolResult::interrupted`, records the message's later calls as not run without starting them, and ends the turn. Refuse calls to tools that were not offered in the request without calling the tools stack. `aw::tools::call` returns only the result, discarding progress, for calls nobody watches. See [references/tool-loop.md](references/tool-loop.md).
- List tools with `req.tools = aw::tools::list().await?` before preparing each request. In particular, rebuild the tool list when `aw::turn::step().await?` returns `aw::turn::StepOutcome::Reloaded` so the model sees the tools available for its next completion.
- Record every message with `aw::Conversation::append` and build each request from `aw::Conversation::load()`: the conversation is the session's one shared record, which other hooks read and compaction may replace between requests. Only the driver writes it without a grant.
- Tell the output stack about the session with `aw::output::notify`: `Event::SessionStart`, `TurnStart` and `TurnEnd` around each turn, `Event::Tool` for each tool call, `Event::Error` for a failure that ended a turn, and `SessionEnd`, also when the session fails. A completion's own failure is already in the stream `aw::driver::render` showed; do not repeat it.
- Call `aw::driver::close_dangling_calls()?` once, before the first `aw::input::next()`. A session may be resumed (`aw --resume`) after aw was killed during a turn; this answers each tool call left without a result with the error `the session ended before this call finished. It may have taken effect. Check before you try it again.` Model providers require a result for every call. Never run those calls again or resend the last message: wait for the user. It does nothing in a new session.
- A `Completion` with `interrupted` set was cut short: the user pressed Ctrl-C, or the model's events ended without `ModelEvent::Stop`, in which case `ended_early` is set too. It holds what arrived, without tool calls. Append it either way. After `ended_early` end the turn as failed, with an error such as `Error::Unavailable("the model's answer ended early".into())`, and do not notify it: the output stack saw the stream end.
- Call `aw::input::next()` to start a turn. When it returns, run-time setting changes take effect and aw processes any manifest reload still queued.
- To let eligible manifest reloads apply during a turn, call `aw::turn::step().await?` between tool steps. Wait for every tool call of the step to return, including concurrent calls, and append all the results before calling `step`. Request the next completion after it returns. Only batches affecting model, context, tools or gate hooks, with no `[aw]` changes or restart, may apply here. Drivers that omit `step` reload at the turn boundary.
- In a chat the user can send messages while a turn runs; the input hook queues them. A driver that does nothing more gets each one from `aw::input::next()`, as a turn of its own after the current one. To take them into the running turn, call `aw::input::take_waiting().await?`, which returns at once with the messages already waiting (often none), and append them as user messages. Slash commands stay queued, with what follows them, for `next`. Both `take_waiting` and `waiting` leave settings and reloads queued. The default driver takes messages after appending tool results with `queued = "between-steps"`. With `reload = "next-step"` it then calls `step`, even if `queued = "next-turn"`. The two settings are independent.

```rust
use aw::prelude::*;

/// Records a step and lets aw apply a queued reload before the next request.
async fn finish_step(results: Vec<ToolResult>) -> aw::Result<()> {
    aw::Conversation::append(&Message::tool_results(results))?;
    for message in aw::input::take_waiting().await? {
        aw::Conversation::append(&message)?;
    }
    aw::turn::step().await?;
    Ok(())
}
```

- `aw::input::waiting().await` completes when `take_waiting` would return a message. It never completes when nothing can be taken (an input hook that does not queue, a slash command at the head of the queue), so never await it alone: race it against other work, such as a long tool call, and drop it when the turn ends.
- Build requests and other values with their constructors and `with_` methods, and give a `match` a `_` arm: the SDK's types are `#[non_exhaustive]`.
- `guest/components/aw-driver-default` is the complete reference loop.

## Build, test and add

```sh
aw new --kind driver my-driver   # crate, test case and manifest entry
cd my-driver && aw test                 # build for wasm32-wasip3, run tests/*.toml
aw add target/wasm32-wasip3/release/my_driver.wasm
```

`aw test` writes `tests/<case>.golden` on the first run and compares later runs with it; use the `aw-hook-testing` skill for the case format. `aw inspect <file.wasm>` shows what the component exports, imports and requests; `aw check` shows what a manifest grants it.

## Rules

- Depend only on `aw-sdk` (crate `aw`) and ordinary crates; never on WIT bindings or host crates.
- The struct is the hook's `config`: derive `serde::Deserialize` and `aw::Config`, add `#[serde(deny_unknown_fields)]`, give every field a doc comment written for whoever sets it (the model reads it in `manifest_available`), state each `#[serde(default = "f")]` default with `#[config(default = …)]` (or `default_doc = "…"`), and type every field exactly, since aw checks inside it: `Vec<T>` for a list, `BTreeMap<String, T>` for a table of any names, a struct deriving `aw::ConfigShape` with `#[serde(deny_unknown_fields)]` for a table of fixed keys, a unit enum deriving `aw::ConfigShape` for fixed words. Put secrets in `aw::Secret<String>`, at any depth (configured as `{ env = "NAME" }`, optionally with `format = "Bearer {}"`); a reference anywhere else is refused, and a `serde_json::Value` takes none unless the field says `#[config(secrets)]`. aw then refuses a config the component cannot read before the hook starts, at any depth (AW0146 to AW0151).
- Request every capability in the attribute, e.g. `#[aw::hook(permissions(http = ["api.example.com:443"]))]`. A request grants nothing; the manifest grants it.
- Return `aw::Error` variants with sentence messages: `InvalidInput`, `Unavailable` (retryable), `Backend`, `Denied`, `Unsupported`. The sixth, `Failed`, is the host's: it reports a hook that trapped or ran out of time, so never return it yourself. Never panic: a panic traps the component.
- No `unsafe`: hook crates deny `unsafe_code`.
