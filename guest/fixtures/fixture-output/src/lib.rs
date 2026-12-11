//! Test fixture: an output hook that assembles the streamed events into one
//! assistant message without rendering anything.

// SAFETY: the canonical ABI glue wit-bindgen generates for this world's
// imports and exports. Its invariants are wit-bindgen's and the component
// model's, which the host checks when it validates the component; this crate
// adds none. Rejected alternative: aw-sdk, which these fixtures leave out on
// purpose so they test the WIT contract alone.
#[allow(unsafe_code)]
mod bindings {
    wit_bindgen::generate!({
        world: "aw:worlds/output-hook",
        path: ["../../../wit/deps/config.wit", "../../../wit/aw-hooks", "../../../wit/aw-host", "../../../wit/aw-worlds"],
        generate_all,
    });

    use super::Output;
    export!(Output);
}

use bindings::*;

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
