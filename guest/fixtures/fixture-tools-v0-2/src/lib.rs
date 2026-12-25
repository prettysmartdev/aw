//! A tools hook built against the frozen aw:hooks@0.2.0 contract.
//! Offers `tool` with the answer `result`, after sending its name as
//! progress, and passes other calls down with their progress.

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
            "../../../wit/released/v0.2.0/aw-hooks",
            "../../../wit/released/v0.2.0/aw-host",
            "../../../wit/released/v0.2.0/aw-worlds",
        ],
        generate_all,
    });

    use super::Tools;
    export!(Tools);
}

use bindings::*;

use aw::hooks::tools;
use aw::hooks::types::{HookError, ResultPart, ToolCall, ToolProgress, ToolResult, ToolSpec};
use wit_bindgen::{FutureReader, StreamReader};

struct Tools;

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}

impl exports::aw::hooks::tools::Guest for Tools {
    async fn list() -> Result<Vec<ToolSpec>, HookError> {
        let mut specs = tools::list().await?;
        if let Some(name) = config("tool") {
            specs.insert(
                0,
                ToolSpec {
                    name,
                    description: "A released tool.".into(),
                    input_schema: r#"{"type":"object"}"#.into(),
                    ext: Vec::new(),
                },
            );
        }
        Ok(specs)
    }

    async fn call(call: ToolCall) -> (StreamReader<ToolProgress>, FutureReader<Result<ToolResult, HookError>>) {
        if config("tool").as_deref() != Some(&call.name) {
            // Exercise the released import as well as the released export.
            return tools::call(call).await;
        }
        let (mut writer, progress) = wit_stream::new();
        let (settle, result) = wit_future::new(|| Err(HookError::Backend("call cancelled".into())));
        wit_bindgen::spawn_local(async move {
            let item = ToolProgress {
                output: Vec::new(),
                status: Some(call.name),
                done: None,
                deadline: None,
                ext: Vec::new(),
            };
            let _ = writer.write_one(item).await;
            drop(writer);
            let answer = ToolResult {
                call_id: call.id,
                content: vec![ResultPart::Text(config("result").unwrap_or_default())],
                is_error: false,
                status: None,
                ext: Vec::new(),
            };
            let _ = settle.write(Ok(answer)).await;
        });
        (progress, result)
    }
}
