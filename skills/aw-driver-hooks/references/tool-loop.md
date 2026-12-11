# The tool loop

After rendering a reply, run the tool calls it made and ask the model again until it answers without calls:

```rust
loop {
    let mut req = Request::new(messages.clone());
    req.tools = aw::tools::list().await?;
    let offered: Vec<String> = req.tools.iter().map(|tool| tool.name.clone()).collect();
    let req = aw::context::prepare(req).await?;
    let rendered = aw::output::render(aw::model::complete(req).await?).await?;
    messages.push(rendered.message);
    if rendered.calls.is_empty() {
        break;
    }
    for call in rendered.calls {
        let result = if !offered.contains(&call.name) {
            ToolResult::error(&call, "that tool was not offered")
        } else {
            match aw::gate::check(call.clone()).await? {
                Decision::Allow(call) => match aw::tools::call(call.clone()).await? {
                    CallOutcome::Handled(result) => result,
                    CallOutcome::NotMine => ToolResult::error(&call, "no hook has that tool"),
                },
                Decision::Deny(reason) => ToolResult::error(&call, &format!("refused: {reason}")),
                Decision::Pass => ToolResult::error(&call, "refused: no gate allowed the call"),
            }
        };
        messages.push(Message::tool_result(result));
    }
}
```

The helper names above (`ToolResult::error`, `Message::tool_result`) stand for building those values; check `aw-sdk`'s documentation (`cargo doc -p aw-sdk --open` in `guest/`) and `aw-driver-default` for the exact constructors.

Rules the loop must keep:

- A call runs only after a gate returns `Allow`, and the call that runs is the one the gate returned.
- A call to a tool that was not offered is refused without asking the gate.
- `Pass` from the whole stack is a denial.
- Show each run through `aw::output::show_tool` so the user sees what happened.
