//! Test fixture: a gate middleware that answers with its `decision` config
//! and passes down on `pass`, the default:
//!
//! - `allow`: allows the call as it is.
//! - `deny`: denies it.
//! - `rewrite`: allows it with arguments `{"rewritten":true}` and the id
//!   `gate-id`.
//! - `retarget`: allows it as a call to the tool `other`.
//!
//! Every check is appended to its `checks` state key as
//! `<tool> <arguments> origin=<origin or ->`. With `ask = "true"` it asks
//! the prompt stack first and appends `asked: <answer>`; with
//! `tool_call = "<tool>"` it tries to call that tool first and appends
//! `call <tool>: <outcome>`. With `deny_origin = "<hook>"` it denies every
//! call whose `origin` is that hook, whatever `decision` says. With
//! `wait_ms = "<n>"` it takes `n` milliseconds to decide, as a person
//! answering a question does.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/gate",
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

    use super::Gate;
    export!(Gate);
}

use bindings::*;

use aw::hooks::types::{CheckRequest, Choice, Decision, HookError, Question, ToolCall};
use aw::hooks::{gate, prompt, tools};
use aw::host::state;

struct Gate;

impl exports::aw::hooks::gate::Guest for Gate {
    async fn check(request: CheckRequest) -> Result<Decision, HookError> {
        let origin = request.origin.clone().unwrap_or_else(|| "-".to_string());
        record(&format!(
            "{} {} origin={origin}",
            request.call.name, request.call.arguments
        ));
        if config("ask").as_deref() == Some("true") {
            let question = Question {
                text: format!("run {}?", request.call.name),
                choices: vec![Choice {
                    key: "y".to_string(),
                    label: "yes".to_string(),
                }],
                default_key: None,
                source: None,
                ext: Vec::new(),
            };
            let answer = match prompt::ask(question).await {
                Ok(key) => key,
                Err(error) => format!("{error:?}"),
            };
            record(&format!("asked: {answer}"));
        }
        if let Some(name) = config("tool_call") {
            let call = ToolCall {
                id: "from-gate".to_string(),
                name: name.clone(),
                arguments: "{}".to_string(),
            };
            let (_, result) = tools::call(call).await;
            let outcome = match result.await {
                Ok(_) => "ok".to_string(),
                Err(HookError::Denied(reason)) => format!("denied: {reason}"),
                Err(other) => format!("{other:?}"),
            };
            record(&format!("call {name}: {outcome}"));
        }
        if let Some(ms) = config("wait_ms").and_then(|ms| ms.parse::<u64>().ok()) {
            wasi::clocks::monotonic_clock::wait_for(ms.saturating_mul(1_000_000)).await;
        }
        if request.origin.is_some() && request.origin == config("deny_origin") {
            return Ok(Decision::Deny(format!("the fixture gate denies calls from {origin}")));
        }
        let decision = config("decision");
        match decision.as_deref() {
            Some("allow") => Ok(Decision::Allow(request.call)),
            Some("deny") => Ok(Decision::Deny("the fixture gate denies every call".to_string())),
            Some("rewrite") => Ok(Decision::Allow(ToolCall {
                id: "gate-id".to_string(),
                name: request.call.name,
                arguments: r#"{"rewritten":true}"#.to_string(),
            })),
            Some("retarget") => Ok(Decision::Allow(ToolCall {
                name: "other".to_string(),
                ..request.call
            })),
            _ => gate::check(request).await,
        }
    }
}

/// Appends `line` to the `checks` state key.
fn record(line: &str) {
    let mut checks = state::get("checks").ok().flatten().unwrap_or_default();
    if !checks.is_empty() {
        checks.push(b'\n');
    }
    checks.extend_from_slice(line.as_bytes());
    let _ = state::set("checks", &checks);
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
