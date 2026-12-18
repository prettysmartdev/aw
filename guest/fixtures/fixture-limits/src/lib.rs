//! Test fixture: a tools hook that breaks its limits on request.
//!
//! `spin` computes forever, so it trips the call deadline; `grow {mb}`
//! allocates that many megabytes, so a small memory cap traps it; `ping`
//! answers `pong`, showing the hook works again after a failed call.
//!
//! The others make the host hold memory for the hook, which its memory cap
//! does not count: `fields {n}` keeps that many sets of HTTP headers open;
//! `header {bytes}` puts one header of that size in a set; `lines {n}`
//! passes that many empty strings in one call; `checks {n}` has that many
//! `gate.check` calls in flight at once.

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

    use super::Limits;
    export!(Limits);
}

use bindings::*;

use aw::hooks::types::{HookError, ResultPart, ToolCall, ToolResult, ToolSpec};
use wasi::http::types::Fields;

struct Limits;

impl exports::aw::hooks::tools::Guest for Limits {
    async fn list() -> Result<Vec<ToolSpec>, HookError> {
        Ok(["spin", "grow", "ping", "fields", "header", "lines", "checks"]
            .into_iter()
            .map(|name| ToolSpec {
                name: name.to_string(),
                description: format!("Fixture tool {name}."),
                input_schema: r#"{"type":"object"}"#.to_string(),
                ext: Vec::new(),
            })
            .collect())
    }

    async fn call(
        call: ToolCall,
    ) -> (
        wit_bindgen::StreamReader<aw::hooks::types::ToolProgress>,
        wit_bindgen::FutureReader<Result<ToolResult, HookError>>,
    ) {
        let (_, stream) = wit_stream::new();
        let (settle, result) = wit_future::new(|| Err(HookError::Backend("call cancelled".into())));
        wit_bindgen::spawn_local(async move {
            let outcome = run_tool(call).await;
            let _ = settle.write(outcome).await;
        });
        (stream, result)
    }
}

async fn run_tool(call: ToolCall) -> Result<ToolResult, HookError> {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let number = |name: &str| args[name].as_u64().unwrap_or(1) as usize;
    let content = match call.name.as_str() {
        "spin" => spin(),
        "grow" => {
            let megabytes = number("mb");
            let buffer = vec![1u8; megabytes * 1024 * 1024];
            format!("grew {}", std::hint::black_box(buffer).len())
        }
        "ping" => "pong".to_string(),
        "fields" => {
            let held: Vec<Fields> = (0..number("n")).map(|_| Fields::new()).collect();
            format!("held {}", held.len())
        }
        "header" => {
            let value = vec![b'x'; number("bytes")];
            match Fields::new().append("x-fixture", &value) {
                Ok(()) => "set".to_string(),
                Err(error) => format!("refused: {error:?}"),
            }
        }
        "lines" => {
            let lines = vec![String::new(); number("n")];
            match aw::host::terminal::set_live(&lines) {
                Ok(()) => "shown".to_string(),
                Err(_) => "not shown".to_string(),
            }
        }
        "checks" => checks(number("n"), &call).await,
        _ => return Err(HookError::InvalidInput(format!("no tool named `{}`", call.name))),
    };
    Ok(ToolResult {
        call_id: call.id,
        content: vec![ResultPart::Text(content)],
        is_error: false,
        status: None,
        ext: Vec::new(),
    })
}

/// Has `count` `gate.check` calls in flight at once and says how many were
/// answered, and how the first that failed did.
async fn checks(count: usize, call: &ToolCall) -> String {
    let request = aw::hooks::types::CheckRequest {
        call: call.clone(),
        spec: None,
        origin: None,
        ext: Vec::new(),
    };
    let answers = futures::future::join_all((0..count).map(|_| aw::hooks::gate::check(request.clone()))).await;
    let answered = answers.iter().filter(|answer| answer.is_ok()).count();
    match answers.into_iter().find_map(Result::err) {
        Some(error) => format!("{answered} answered; {error:?}"),
        None => format!("{answered} answered"),
    }
}

fn spin() -> String {
    let mut counter = 0u64;
    loop {
        counter = std::hint::black_box(counter.wrapping_add(1));
    }
}
