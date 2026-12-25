//! Test fixture: a model hook.
//!
//! As the last entry of its stack it streams its `reply` config (default: the
//! last user message) and, when `tool_call` names a tool and the turn has no
//! tool result yet, asks for that tool first. With `ends_early` set its reply
//! ends without a stop; when that is `queued`, only once the user has queued a
//! line, which needs the `terminal` grant. As middleware (with `prefix`
//! set) it streams the prefix and then the next model's events.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/model",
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

    use super::Model;
    export!(Model);
}

use bindings::*;

use aw::hooks::model;
use aw::hooks::types::{HookError, Message, ModelEvent, ModelInfo, Part, Request, Role, StopReason, ToolCall, Usage};
use wit_bindgen::StreamReader;

struct Model;

impl exports::aw::hooks::model::Guest for Model {
    async fn complete(req: Request) -> StreamReader<ModelEvent> {
        let (mut writer, reader) = wit_stream::new();
        if let Some(prefix) = config("prefix") {
            let mut next = model::complete(req).await;
            wit_bindgen::spawn_local(async move {
                if writer.write_one(ModelEvent::TextDelta(prefix)).await.is_some() {
                    return;
                }
                while let Some(event) = next.next().await {
                    if writer.write_one(event).await.is_some() {
                        return;
                    }
                }
            });
            return reader;
        }
        let events = terminal_events(&req);
        wit_bindgen::spawn_local(async move {
            writer.write_all(events).await;
            if config("ends_early").as_deref() == Some("queued") {
                aw::host::terminal::line_queued().await;
            }
        });
        reader
    }

    async fn models() -> Result<Vec<ModelInfo>, HookError> {
        if config("prefix").is_some() {
            return model::models().await;
        }
        if config("models").as_deref() == Some("none") {
            return Err(HookError::Unsupported);
        }
        Ok(vec![
            ModelInfo {
                id: "fixture-large".to_string(),
                label: Some("Fixture large".to_string()),
                ext: vec![("aw.context-window".to_string(), "200000".to_string())],
            },
            ModelInfo {
                id: "fixture-small".to_string(),
                label: None,
                ext: Vec::new(),
            },
        ])
    }
}

fn terminal_events(req: &Request) -> Vec<ModelEvent> {
    let usage = ModelEvent::Usage(Usage {
        input_tokens: 10,
        output_tokens: 5,
        cache_read_tokens: None,
        cache_write_tokens: None,
        model: Some("fixture".to_string()),
        cost_usd: None,
        reasoning_tokens: None,
        ext: Vec::new(),
    });
    let awaiting_tool = req.messages.last().is_some_and(|m| m.role == Role::User);
    if let (Some(tool), true) = (config("tool_call"), awaiting_tool) {
        let call = ToolCall {
            id: "call-1".to_string(),
            name: tool,
            arguments: "{}".to_string(),
        };
        return vec![ModelEvent::ToolCall(call), usage, ModelEvent::Stop(StopReason::ToolUse)];
    }
    let reply = config("reply").unwrap_or_else(|| last_user_text(&req.messages));
    if config("ends_early").is_some() {
        return vec![ModelEvent::TextDelta(reply)];
    }
    vec![
        ModelEvent::TextDelta(reply),
        usage,
        ModelEvent::Stop(StopReason::EndTurn),
    ]
}

fn last_user_text(messages: &[Message]) -> String {
    let Some(message) = messages.iter().rev().find(|m| m.role == Role::User) else {
        return String::new();
    };
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn config(key: &str) -> Option<String> {
    wasi::config::store::get(key).ok().flatten()
}
