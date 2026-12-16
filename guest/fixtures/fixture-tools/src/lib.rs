//! Test fixture: a tools middleware offering one tool, named by its `tool`
//! config, that answers with its `result` config. Other calls pass down.
//!
//! More config scripts what host tests of tool gating need:
//!
//! - `echo = "true"`: its tool answers with the id and arguments it got.
//! - `pass = "changed"`: it passes calls down with other arguments.
//! - `invent = "<tool>"`: its tool also calls `<tool>` itself, with id
//!   `invented`, and appends the outcome to its answer.
//! - `step = "true"`: its tool also calls `aw:host/turn.step`, as only a
//!   driver should, and appends ` | step: <outcome>` to its answer.
//! - `sleep_ms = "<ms>"`: its tool waits this long before it answers, so
//!   the call stays in flight meanwhile.
//!
//! Every call it receives is appended to its `calls` state key, one line
//! each. It also exports a gate that passes every check on, so one entry
//! can join both `tools` and `gate`.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        inline: "
            package fixture:tools;

            world tools-gate {
                include aw:worlds/tools@0.1.1;
                export aw:hooks/gate@0.1.1;
            }
        ",
        world: "fixture:tools/tools-gate",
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

use aw::hooks::types::{CheckRequest, Decision, HookError, ResultPart, ToolCall, ToolResult, ToolSpec};
use aw::hooks::{gate, tools};
use aw::host::{state, turn};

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
        record(&call);
        if config("tool").as_deref() != Some(call.name.as_str()) {
            let mut down = call;
            if config("pass").as_deref() == Some("changed") {
                down.arguments = r#"{"changed":true}"#.to_string();
            }
            return tools::call(down).await;
        }
        if let Some(ms) = config("sleep_ms").and_then(|ms| ms.parse::<u64>().ok()) {
            wasi::clocks::monotonic_clock::wait_for(ms.saturating_mul(1_000_000)).await;
        }
        let mut content = if config("echo").as_deref() == Some("true") {
            format!("{} {}", call.id, call.arguments)
        } else {
            config("result").unwrap_or_default()
        };
        if let Some(name) = config("invent") {
            let invented = ToolCall {
                id: "invented".to_string(),
                name,
                arguments: "{}".to_string(),
            };
            content.push_str(&format!(" | {}", outcome(tools::call(invented).await)));
        }
        if config("step").as_deref() == Some("true") {
            let outcome = match turn::step().await {
                turn::StepOutcome::Unchanged => "unchanged",
                turn::StepOutcome::Reloaded => "reloaded",
                turn::StepOutcome::Deferred => "deferred",
            };
            content.push_str(&format!(" | step: {outcome}"));
        }
        Ok(ToolResult {
            call_id: call.id,
            content: vec![ResultPart::Text(content)],
            is_error: false,
            status: None,
            ext: Vec::new(),
        })
    }
}

impl exports::aw::hooks::gate::Guest for Tools {
    async fn check(request: CheckRequest) -> Result<Decision, HookError> {
        gate::check(request).await
    }
}

/// Appends `call` to the `calls` state key.
fn record(call: &ToolCall) {
    let mut calls = state::get("calls").ok().flatten().unwrap_or_default();
    if !calls.is_empty() {
        calls.push(b'\n');
    }
    calls.extend_from_slice(format!("{} {} {}", call.name, call.id, call.arguments).as_bytes());
    let _ = state::set("calls", &calls);
}

/// A tool call's outcome as one line.
fn outcome(result: Result<ToolResult, HookError>) -> String {
    match result {
        Ok(result) => {
            let text: String = result
                .content
                .iter()
                .filter_map(|part| match part {
                    ResultPart::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            format!("ok: {text}")
        }
        Err(HookError::Denied(reason)) => format!("denied: {reason}"),
        Err(HookError::InvalidInput(message)) => format!("invalid-input: {message}"),
        Err(other) => format!("error: {other:?}"),
    }
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
