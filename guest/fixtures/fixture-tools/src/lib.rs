//! Test fixture: a tools middleware offering one tool, named by its `tool`
//! config, that answers with its `result` config. Other calls pass down.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/tools",
        path: [
            "../../../wit/deps/clocks.wit",
            "../../../wit/deps/random.wit",
            "../../../wit/deps/filesystem.wit",
            "../../../wit/deps/sockets.wit",
            "../../../wit/deps/cli.wit",
            "../../../wit/deps/http.wit",
            "../../../wit/deps/config.wit",
            "../../../wit/aw-hooks",
            "../../../wit/aw-host",
            "../../../wit/aw-worlds",
        ],
        generate_all,
    });

    use super::Tools;
    export!(Tools);
}

use bindings::*;

use aw::hooks::tools;
use aw::hooks::types::{HookError, ResultPart, ToolCall, ToolResult, ToolSpec};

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
                    ext: Vec::new(),
                },
            );
        }
        Ok(specs)
    }

    async fn call(call: ToolCall) -> Result<ToolResult, HookError> {
        if config("tool").as_deref() != Some(call.name.as_str()) {
            return tools::call(call).await;
        }
        Ok(ToolResult {
            call_id: call.id,
            content: vec![ResultPart::Text(config("result").unwrap_or_default())],
            is_error: false,
            status: None,
            ext: Vec::new(),
        })
    }
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
