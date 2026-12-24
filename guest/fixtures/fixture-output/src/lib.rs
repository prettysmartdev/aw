//! Test fixture: an output hook that reads every event and shows nothing.
//!
//! It appends each refused tool call it is told about to its `events` state
//! key as `refused <tool>: <reason>`, and each progress item to its
//! `progress` key as `<call id>: <status>` followed by ` | <stream>
//! <bytes> <text>` for each output chunk, the text cut to its first
//! character when longer than 32 bytes. With `tool_call = "<tool>"` it tries
//! to call that tool when the session starts and appends
//! `call <tool>: <outcome>` to its `calls` state key.
//!
//! Each call it is told has started or finished is appended to its `tools`
//! state key as `started <tool> <id>` or
//! `finished <tool> <id> <ok|failed|interrupted> <duration-ms>`. With
//! `live = "<text>"` it shows `<text>` as its live line when the session
//! starts and appends `live: <outcome>` to its `calls` state key.
//!
//! It also exports a prompt, which answers with the first choice's key,
//! or, with `tool_call`, tries that call first and answers with its
//! outcome, so one component serves both kinds as `aw-output-cli` does.
//! With `pass = "true"` it is a prompt middleware instead: it passes the
//! question down.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        inline: "
            package fixture:output;

            world output-prompt {
                include aw:worlds/output@0.2.0;
                export aw:hooks/prompt@0.2.0;
            }
        ",
        world: "fixture:output/output-prompt",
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

    use super::Output;
    export!(Output);
}

use bindings::*;

use aw::hooks::types::{Event, HookError, ModelEvent, OutputStream, Question, ToolActivity, ToolCall};
use aw::hooks::{prompt, tools};
use aw::host::state;
use wit_bindgen::StreamReader;

struct Output;

impl exports::aw::hooks::output::Guest for Output {
    async fn render(mut events: StreamReader<ModelEvent>) -> Result<(), HookError> {
        while events.next().await.is_some() {}
        Ok(())
    }

    async fn notify(event: Event) -> Result<(), HookError> {
        match event {
            Event::SessionStart => {
                if let Some(outcome) = try_call().await {
                    append("calls", &outcome);
                }
                if let Some(text) = config("live") {
                    let outcome = match aw::host::terminal::set_live(&[text]) {
                        Ok(()) => "ok".to_string(),
                        Err(error) => format!("{error:?}"),
                    };
                    append("calls", &format!("live: {outcome}"));
                }
            }
            Event::Tool(ToolActivity::Started(call)) => {
                append("tools", &format!("started {} {}", call.name, call.id));
            }
            Event::Tool(ToolActivity::Finished(run)) => {
                let outcome = if run.result.status.as_deref() == Some("interrupted") {
                    "interrupted"
                } else if run.result.is_error {
                    "failed"
                } else {
                    "ok"
                };
                let line = format!(
                    "finished {} {} {outcome} {}",
                    run.call.name, run.call.id, run.duration_ms
                );
                append("tools", &line);
            }
            Event::Tool(ToolActivity::Progress(update)) => {
                if config("relay").is_some() {
                    return aw::hooks::output::notify(Event::Tool(ToolActivity::Progress(update))).await;
                }
                let mut line = format!("{}: {}", update.call_id, update.progress.status.unwrap_or_default());
                for chunk in update.progress.output {
                    let stream = match chunk.stream {
                        OutputStream::Stdout => "stdout",
                        OutputStream::Stderr => "stderr",
                    };
                    let text = if chunk.text.len() > 32 {
                        chunk.text.chars().next().map(String::from).unwrap_or_default()
                    } else {
                        chunk.text.clone()
                    };
                    line.push_str(&format!(" | {stream} {} {text}", chunk.text.len()));
                }
                append("progress", &line);
            }
            Event::Tool(ToolActivity::Refused(refusal)) => {
                append("events", &format!("refused {}: {}", refusal.call.name, refusal.reason));
            }
            _ => {}
        }
        Ok(())
    }
}

impl exports::aw::hooks::prompt::Guest for Output {
    async fn ask(question: Question) -> Result<String, HookError> {
        if let Some(outcome) = try_call().await {
            return Ok(outcome);
        }
        if config("pass").as_deref() == Some("true") {
            return prompt::ask(question).await;
        }
        question
            .choices
            .first()
            .map(|choice| choice.key.clone())
            .ok_or(HookError::Unsupported)
    }
}

/// Tries the call `tool_call` names, if any: `call <tool>: <outcome>`.
async fn try_call() -> Option<String> {
    let name = config("tool_call")?;
    let call = ToolCall {
        id: "from-output".to_string(),
        name: name.clone(),
        arguments: "{}".to_string(),
    };
    let (_, result) = tools::call(call).await;
    let outcome = match result.await {
        Ok(_) => "ok".to_string(),
        Err(HookError::Denied(reason)) => format!("denied: {reason}"),
        Err(other) => format!("{other:?}"),
    };
    Some(format!("call {name}: {outcome}"))
}

/// Appends `line` to the state key `key`.
fn append(key: &str, line: &str) {
    let mut lines = state::get(key).ok().flatten().unwrap_or_default();
    if !lines.is_empty() {
        lines.push(b'\n');
    }
    lines.extend_from_slice(line.as_bytes());
    let _ = state::set(key, &lines);
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
