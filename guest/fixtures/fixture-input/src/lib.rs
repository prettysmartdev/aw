//! Test fixture: an input hook that yields the messages in its `messages`
//! config (a JSON array of strings), then ends the session.

wit_bindgen::generate!({
    world: "aw:hooks/input-hook",
    path: ["../../../wit/deps/config.wit", "../../../wit/aw-host", "../../../wit/aw-hooks"],
    generate_all,
});

use std::sync::atomic::{AtomicUsize, Ordering};

use aw::hooks::types::{HookError, Message, Part, Role};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Input;

impl exports::aw::hooks::input::Guest for Input {
    async fn next() -> Result<Option<Message>, HookError> {
        let messages: Vec<String> = match wasi::config::store::get("messages") {
            Ok(Some(json)) => {
                serde_json::from_str(&json).map_err(|error| HookError::InvalidInput(error.to_string()))?
            }
            _ => Vec::new(),
        };
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        Ok(messages.get(index).map(|text| Message {
            role: Role::User,
            parts: vec![Part::Text(text.clone())],
        }))
    }
}

export!(Input);
