//! Test fixture: an output hook that assembles the streamed events into one
//! assistant message without rendering anything.

wit_bindgen::generate!({
    world: "aw:hooks/output-hook",
    path: ["../../../wit/deps/config.wit", "../../../wit/aw-host", "../../../wit/aw-hooks"],
    generate_all,
});

use aw::hooks::types::{HookError, Message, ModelEvent, Part, Rendered, Role, ToolActivity};
use wit_bindgen::StreamReader;

struct Output;

impl exports::aw::hooks::output::Guest for Output {
    async fn render(mut events: StreamReader<ModelEvent>) -> Result<Rendered, HookError> {
        let mut text = String::new();
        let mut calls = Vec::new();
        while let Some(event) = events.next().await {
            match event {
                ModelEvent::TextDelta(delta) => text.push_str(&delta),
                ModelEvent::ToolCall(call) => calls.push(call),
                _ => {}
            }
        }
        let mut parts = vec![Part::Text(text)];
        parts.extend(calls.iter().cloned().map(Part::ToolCall));
        Ok(Rendered {
            message: Message {
                role: Role::Assistant,
                parts,
            },
            calls,
        })
    }

    async fn show_tool(_activity: ToolActivity) -> Result<(), HookError> {
        Ok(())
    }
}

export!(Output);
