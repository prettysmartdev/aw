//! Test fixture: a tools middleware offering one tool, named by its `tool`
//! config, that answers with its `result` config. Other calls pass down.

wit_bindgen::generate!({
    world: "aw:hooks/tools-middleware",
    path: ["../../../wit/deps/config.wit", "../../../wit/aw-host", "../../../wit/aw-hooks"],
    generate_all,
});

use aw::hooks::tools;
use aw::hooks::types::{CallOutcome, HookError, ToolCall, ToolResult, ToolSpec};

struct Tools;

impl exports::aw::hooks::tools::Guest for Tools {
    async fn list() -> Result<Vec<ToolSpec>, HookError> {
        let mut specs = tools::list().await?;
        if let Some(name) = config("tool") {
            specs.insert(
                0,
                ToolSpec {
                    name,
                    description: "A fixture tool.".to_string(),
                    input_schema: r#"{"type":"object"}"#.to_string(),
                },
            );
        }
        Ok(specs)
    }

    async fn call(call: ToolCall) -> Result<CallOutcome, HookError> {
        if config("tool").as_deref() != Some(call.name.as_str()) {
            return tools::call(call).await;
        }
        Ok(CallOutcome::Handled(ToolResult {
            call_id: call.id,
            content: config("result").unwrap_or_default(),
            is_error: false,
        }))
    }
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}

export!(Tools);
