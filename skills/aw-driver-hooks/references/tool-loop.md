# The tool loop

After rendering a reply, run the tool calls it made and ask the model again until it answers without calls. Every message goes into the conversation, and each request is built from it again, so compaction and other hooks see the same record:

```rust
use aw::prelude::*;
use aw::{Conversation, ToolRefusal};

/// One turn: completes and runs the tool calls the model makes until it
/// answers without any, or the user interrupts a call.
async fn turn() -> aw::Result<()> {
    loop {
        let offered = aw::tools::list().await?;
        let messages = Conversation::load().into_messages();
        // Check calls against the request the model saw: the context stack
        // may have removed tools from what the tools stack offered.
        let req = aw::context::prepare(Request::new(messages).with_tools(offered)).await?;
        let completion = aw::driver::render(aw::model::complete(req.clone()).await).await?;
        if !completion.message.is_empty() {
            Conversation::append(&completion.message)?;
        }
        if completion.ended_early {
            // The output stack saw the events end without a stop.
            return Err(aw::Error::Unavailable("the model's answer ended early".into()));
        }
        if completion.calls.is_empty() {
            return Ok(());
        }
        let mut results = Vec::new();
        let mut interrupted = false;
        for call in completion.calls {
            if interrupted {
                // Every call needs a result; never start one after an interrupt.
                results.push(ToolResult::error(&call.id, "not run: the turn was interrupted"));
                continue;
            }
            let (result, stop) = run_tool(call, &req).await?;
            results.push(result);
            interrupted = stop;
        }
        Conversation::append(&Message::tool_results(results))?;
        if interrupted {
            // Like an interrupted completion: the turn ends here.
            return Ok(());
        }
        aw::turn::step().await?;
    }
}

/// Runs `call` if `req` offered its tool, and says whether the user
/// interrupted it. aw asks the gates before the tool runs, then reports
/// `started` and `finished` to the output stack itself; `aw::driver::run_tool`
/// relays the call's live progress and reports `refused`.
async fn run_tool(call: ToolCall, req: &Request) -> aw::Result<(ToolResult, bool)> {
    if !req.tools.iter().any(|tool| tool.name == call.name) {
        let reason = "that tool was not offered".to_string();
        let result = ToolResult::error(&call.id, format!("the call was refused: {reason}"));
        aw::output::notify(Event::Tool(ToolActivity::Refused(ToolRefusal::new(call, reason)))).await?;
        return Ok((result, false));
    }
    match aw::driver::run_tool(call.clone()).await? {
        ToolOutcome::Ran(result) => Ok((result, false)),
        ToolOutcome::Refused(reason) => Ok((ToolResult::error(&call.id, format!("the call was refused: {reason}")), false)),
        // aw has already reported the call as interrupted.
        ToolOutcome::Interrupted { .. } => Ok((ToolResult::interrupted(&call.id), true)),
        _ => Ok((ToolResult::error(&call.id, "the call ended in a way this driver does not know"), false)),
    }
}
```

Rules the loop must keep:

- Every tool call in the conversation needs a result. Calls that aw was killed during have none: call `aw::driver::close_dangling_calls()` once, before the session's first `aw::input::next()`, and never run them again.
- For step-boundary reloads, await `aw::turn::step()` once all tool calls for the step have returned and you have appended their results. If you run calls concurrently, wait for all of them. When taking queued messages, append those before `step` as well. Then build the next request with a fresh tool list, as this loop does. The host returns `Unchanged` if another hook is still serving a call, `Reloaded` if the reload applied, and `Deferred` if it waits for the turn boundary. A driver that skips `step` gets reloads at the turn boundary.
- Run the model's calls with `aw::driver::run_tool`, not `aw::tools::call`: it relays the call's live progress (a running command's output, its status and deadline) to the output stack, at most once per call every 100 ms, and notices Ctrl-C. `aw::tools::call` discards progress; use it for calls the user need not watch.
- Never write progress into the conversation, and never call `aw::output::notify` with `ToolActivity::Progress` yourself around `run_tool`: the model sees only the result, exactly as it would without progress.
- Never call `aw::gate::check`: aw sends every call through the gates before the tool runs, with the spec of the tool called, and runs the arguments the gates allowed. A driver that asks the gates as well makes them run twice for each call, and asks the user twice.
- aw reports `ToolActivity::Started` after the gates allow a call and `Finished` with the duration it measured, from after approval to the tool's return, also for an interrupted call; never report either yourself. `ToolOutcome::Refused(reason)` has already been reported as `Refused` by `run_tool`. A hook failure other than `Denied` arrives as `Ran` with an error result the model can see. `Refused` means the call did not run: the gates denied it, no gate allowed it, no tools hook lists it, or a gate's answer named another tool. Give the model a refused result with the reason.
- `ToolOutcome::Interrupted { duration_ms }`: the user pressed Ctrl-C and the call is already cancelled (aw kills the programs it started). The driver writes the result (`ToolResult::interrupted`), gives every later call of the same message a result without starting it, and ends the turn without asking the model again. Do not take queued messages (`aw::input::take_waiting`) after an interrupt: they go back to the user.
- Refuse a call to a tool that was not offered without calling the tools stack, and report `ToolActivity::Refused` yourself: "offered" means in the request the model saw, after `aw::context::prepare`, not the list from before it, since a context hook may filter tools. aw still gates every call; this only keeps the model to what it was shown.
- `ToolOutcome` is `#[non_exhaustive]`: give its `match` a `_` arm.
