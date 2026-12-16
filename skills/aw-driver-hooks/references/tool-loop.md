# The tool loop

After rendering a reply, run the tool calls it made and ask the model again until it answers without calls. Every message goes into the conversation, and each request is built from it again, so compaction and other hooks see the same record:

```rust
use aw::prelude::*;
use aw::{Conversation, ToolRefusal, ToolRun};

/// One turn: completes and runs the tool calls the model makes until it
/// answers without any.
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
        if completion.calls.is_empty() {
            return Ok(());
        }
        let mut results = Vec::new();
        for call in completion.calls {
            results.push(run_tool(call, &req).await?);
        }
        Conversation::append(&Message::tool_results(results))?;
        aw::turn::step().await?;
    }
}

/// Runs `call` if `req` offered its tool. aw asks the gates before the
/// tool runs and answers `Denied` when they refuse it.
async fn run_tool(call: ToolCall, req: &Request) -> aw::Result<ToolResult> {
    if !req.tools.iter().any(|tool| tool.name == call.name) {
        return refuse(call, "that tool was not offered".into()).await;
    }
    aw::output::notify(Event::Tool(ToolActivity::Started(call.clone()))).await?;
    let started = std::time::Instant::now();
    let result = match aw::tools::call(call.clone()).await {
        Ok(result) => result,
        Err(aw::Error::Denied(reason)) => return refuse(call, reason).await,
        Err(error) => ToolResult::error(&call.id, error.to_string()),
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let run = ToolRun::new(call, result.clone(), duration_ms);
    aw::output::notify(Event::Tool(ToolActivity::Finished(run))).await?;
    Ok(result)
}

async fn refuse(call: ToolCall, reason: String) -> aw::Result<ToolResult> {
    let result = ToolResult::error(&call.id, format!("the call was refused: {reason}"));
    aw::output::notify(Event::Tool(ToolActivity::Refused(ToolRefusal::new(call, reason)))).await?;
    Ok(result)
}
```

Rules the loop must keep:

- For step-boundary reloads, await `aw::turn::step()` once all tool calls for the step have returned and you have appended their results. If you run calls concurrently, wait for all of them. When taking queued messages, append those before `step` as well. Then build the next request with a fresh tool list, as this loop does. The host returns `Unchanged` if another hook is still serving a call, `Reloaded` if the reload applied, and `Deferred` if it waits for the turn boundary. A driver that skips `step` gets reloads at the turn boundary.
- Never call `aw::gate::check`: aw sends every `aw::tools::call` through the gates before the tool runs, with the spec of the tool called, and runs the arguments the gates allowed. A driver that asks the gates as well makes them run twice for each call, and asks the user twice.
- `Err(aw::Error::Denied(reason))` from `aw::tools::call` means the call did not run: the gates denied it, no gate allowed it, no tools hook lists it, or a gate's answer named another tool. Give the model a refused result with the reason, and report `ToolActivity::Refused`, not `Finished`.
- Refuse a call to a tool that was not offered without calling the tools stack. "Offered" means in the request the model saw, after `aw::context::prepare`, not the list from before it: a context hook may filter tools. aw still gates every call; this only keeps the model to what it was shown.
- Any other error is the tool's failure; tell the model, as above.
- Show each run through `aw::output::notify(Event::Tool(…))` so the user sees what happened: `ToolActivity::Started`, then `Finished` with a `ToolRun`, or `Refused` with a `ToolRefusal`. A refused call may follow `Started`, since the gates decide inside `aw::tools::call`.
