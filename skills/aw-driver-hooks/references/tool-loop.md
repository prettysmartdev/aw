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
    }
}

/// Runs `call` if `req` offered its tool and a gate allows it.
async fn run_tool(call: ToolCall, req: &Request) -> aw::Result<ToolResult> {
    let Some(spec) = req.tools.iter().find(|tool| tool.name == call.name).cloned() else {
        return refuse(call, "that tool was not offered".into()).await;
    };
    let call = match aw::gate::check(CheckRequest::new(call.clone()).with_spec(spec)).await? {
        Decision::Allow(allowed) => allowed,
        Decision::Deny(reason) => return refuse(call, reason).await,
        _ => return refuse(call, "no decision this driver knows".into()).await,
    };
    aw::output::notify(Event::Tool(ToolActivity::Started(call.clone()))).await?;
    let started = std::time::Instant::now();
    let result = match aw::tools::call(call.clone()).await {
        Ok(result) => result,
        Err(error) => ToolResult::error(&call.id, error.to_string()),
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let run = ToolRun::new(call, result.clone(), duration_ms);
    aw::output::notify(Event::Tool(ToolActivity::Finished(run))).await?;
    Ok(result)
}

async fn refuse(call: ToolCall, reason: String) -> aw::Result<ToolResult> {
    let result = ToolResult::error(&call.id, format!("refused: {reason}"));
    aw::output::notify(Event::Tool(ToolActivity::Refused(ToolRefusal::new(call, reason)))).await?;
    Ok(result)
}
```

Rules the loop must keep:

- A call runs only after a gate returns `Allow`, and the call that runs is the one the gate returned.
- A call to a tool that was not offered is refused without asking the gate. "Offered" means in the request the model saw, after `aw::context::prepare`, not the list from before it: a context hook may filter tools.
- The gate gets the spec of the tool called, so it can decide on what the tool says it does.
- A call no tools hook has fails with a `hook-error` from the end of the stack; tell the model, as above.
- Show each run through `aw::output::notify(Event::Tool(…))` so the user sees what happened: `ToolActivity::Started`, then `Finished` with a `ToolRun`, or `Refused` with a `ToolRefusal`.
