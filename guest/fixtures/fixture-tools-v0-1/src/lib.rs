//! A tools hook built against the frozen aw:hooks@0.1.0 contract.
//! Offers `tool` with the answer `result` and passes other calls down.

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
            "../../../wit/released/v0.1.0/aw-hooks",
            "../../../wit/released/v0.1.0/aw-host",
            "../../../wit/released/v0.1.0/aw-worlds",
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
                    description: "A legacy tool.".into(),
                    input_schema: r#"{"type":"object"}"#.into(),
                    ext: Vec::new(),
                },
            );
        }
        Ok(specs)
    }

    async fn call(call: ToolCall) -> Result<ToolResult, HookError> {
        if config("tool").as_deref() != Some(&call.name) {
            // Exercise the old import as well as the old export.
            return tools::call(call).await;
        }
        if config("spawn").is_some() {
            use aw::host::process::{Command, spawn};
            let (stdin, reader) = wit_stream::new::<u8>();
            drop(stdin);
            let command = Command {
                program: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    "echo $$ > \"$1\"; exec sleep 30".into(),
                    "sh".into(),
                    call.arguments,
                ],
                cwd: None,
                env: Vec::new(),
            };
            let child = spawn(&command, reader).map_err(|error| HookError::Backend(format!("{error:?}")))?;
            child.wait().await;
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
