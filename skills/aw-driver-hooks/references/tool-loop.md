# The tool loop

After rendering a reply, run the tool calls it made and ask the model again until it answers without calls:

```rust
loop {
    let offered = aw::tools::list().await?;
    let req = Request::new(messages.clone()).with_tools(offered.clone());
    let req = aw::context::prepare(req).await?;
    let completion = aw::driver::render(aw::model::complete(req).await).await?;
    messages.push(completion.message);
    if completion.calls.is_empty() {
        break;
    }
    for call in completion.calls {
        let result = match offered.iter().find(|tool| tool.name == call.name) {
            None => ToolResult::error(&call.id, "that tool was not offered"),
            Some(spec) => match aw::gate::check(CheckRequest::new(call.clone()).with_spec(spec.clone())).await? {
                Decision::Allow(call) => match aw::tools::call(call.clone()).await {
                    Ok(result) => result,
                    Err(error) => ToolResult::error(&call.id, error.to_string()),
                },
                Decision::Deny(reason) => ToolResult::error(&call.id, format!("refused: {reason}")),
                _ => ToolResult::error(&call.id, "refused: no decision this driver knows"),
            },
        };
        messages.push(Message::tool_results([result]));
    }
}
```

Rules the loop must keep:

- A call runs only after a gate returns `Allow`, and the call that runs is the one the gate returned.
- A call to a tool that was not offered is refused without asking the gate.
- The gate gets the spec of the tool called, so it can decide on what the tool says it does.
- A call no tools hook has fails with a `hook-error` from the end of the stack; tell the model, as above.
- Show each run through `aw::output::notify(Event::Tool(…))` so the user sees what happened: `ToolActivity::Started`, then `Finished` with a `ToolRun`, or `Refused` with a `ToolRefusal`.
